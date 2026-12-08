//! End-to-end device qualification: every palette device's generated
//! netlist must parse, build, and SOLVE in rspice-core — not merely
//! string-match. Each bench places real components, wires their
//! terminals, generates the deck through the production
//! `NetlistGenerator`, and runs the engine through the same spec path
//! the simulate action uses.

use super::spec::run_spec_request;
use crate::engine_bridge::EngineBridge;
use crate::execution_artifact::ResolvedExecutionDependencies;
use crate::execution_options::SpecExecutionOptions;
use crate::netlist_gen::{NetlistGenerator, NetlistSourceData};
use rspice_design::schematic::component::Component;
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::schematic::net_label::NetLabel;
use rspice_design::schematic::owned::Schematic;
use rspice_design::schematic::wire::Wire;
use rspice_design_model::Point;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;

struct Bench {
    state: Schematic,
    next_id: u64,
}

impl Bench {
    fn new() -> Self {
        Self {
            state: Schematic::default(),
            next_id: 1,
        }
    }

    fn place(
        &mut self,
        kind: ComponentType,
        x: i32,
        y: i32,
        name: &str,
        value: &str,
        params: &str,
    ) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        let mut component = Component::new(id, kind, Point::new(x, y)).with_name_value(name, value);
        component.params = params.to_owned();
        self.state
            .document_mut_for_test()
            .components
            .push(component);
        self.state.document().components.len() - 1
    }

    fn terminal(&self, index: usize, terminal: usize) -> Point {
        self.state.document().components[index].terminal_positions()[terminal].1
    }

    fn connect(&mut self, from: (usize, usize), to: (usize, usize)) {
        let a = self.terminal(from.0, from.1);
        let b = self.terminal(to.0, to.1);
        let id = self.next_id;
        self.next_id += 1;
        self.state
            .document_mut_for_test()
            .wires
            .push(Wire::segment(id, a, b));
    }

    fn ground(&mut self, at: (usize, usize)) {
        let point = self.terminal(at.0, at.1);
        let id = self.next_id;
        self.next_id += 1;
        // The ground terminal sits 10 units above its anchor position.
        self.state
            .document_mut_for_test()
            .components
            .push(Component::new(
                id,
                ComponentType::Ground,
                Point::new(point.x, point.y + 10),
            ));
    }

    /// Name the net a terminal stands on, with a label on the terminal.
    fn label(&mut self, at: (usize, usize), name: &str) {
        let point = self.terminal(at.0, at.1);
        let id = self.next_id;
        self.next_id += 1;
        self.state
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(id, point, name));
    }

    fn netlist(&self) -> String {
        self.netlist_with_parameters(&[])
    }

    /// The deck with `parameter_lines` where a run writes its design
    /// variables.
    fn netlist_with_parameters(&self, parameter_lines: &[String]) -> String {
        let result = NetlistGenerator::new(&self.state, NetlistSourceData::fixture())
            .finish(&[], parameter_lines);
        assert!(
            result.errors.is_empty(),
            "netlist generation errors: {:?}\n{}",
            result.errors,
            result.netlist
        );
        result.netlist
    }
}

fn solve_op(netlist: &str) {
    let result = run_spec_request(
        &EngineBridge::new(),
        AnalysisSpec::LegacyDcOp,
        SpecExecutionOptions::default(),
        netlist,
        None,
        &ResolvedExecutionDependencies::default(),
        &rspice_core::abort_signal::NoAbort,
    );
    assert!(
        result.is_ok(),
        "OP solve failed: {result:?}\ndeck:\n{netlist}"
    );
}

fn solve_tran(netlist: &str, stop_time: f64, step_time: f64) {
    solve_tran_with_uic(netlist, stop_time, step_time, false)
}

fn solve_tran_with_uic(netlist: &str, stop_time: f64, step_time: f64, uic: bool) {
    let result = run_spec_request(
        &EngineBridge::new(),
        AnalysisSpec::Transient {
            stop_time,
            step_time,
            start_time: 0.0,
            max_timestep: None,
            uic,
        },
        SpecExecutionOptions::default(),
        netlist,
        None,
        &ResolvedExecutionDependencies::default(),
        &rspice_core::abort_signal::NoAbort,
    );
    assert!(
        result.is_ok(),
        "transient solve failed: {result:?}\ndeck:\n{netlist}"
    );
}

#[test]
fn mesfet_bench_solves_op() {
    let mut bench = Bench::new();
    let vd = bench.place(ComponentType::VoltageSource, 0, 0, "VD", "2", "");
    let z = bench.place(ComponentType::Nmesfet, 200, 0, "Z1", "", "");
    bench.connect((vd, 0), (z, 0)); // VD+ -> drain
    bench.ground((vd, 1));
    bench.ground((z, 1)); // gate
    bench.ground((z, 2)); // source
    solve_op(&bench.netlist());
}

/// A generic name bound deliberately solves as readily as a bare placement:
/// the deck carries no card for it, so the engine must resolve the name to
/// the standard defaults at the MESFET and VDMOS bind sites as it does at the
/// diode, bipolar, MOSFET and JFET ones.
#[test]
fn explicitly_bound_generic_names_solve_with_no_card_in_the_deck() {
    for (kind, model, extra_terminals) in [
        (ComponentType::Nmesfet, "NMF", 0),
        (ComponentType::NVdmos, "NVDMOS", 1),
    ] {
        let mut bench = Bench::new();
        let vd = bench.place(ComponentType::VoltageSource, 0, 0, "VD", "5", "");
        let vg = bench.place(ComponentType::VoltageSource, 0, 200, "VG", "5", "");
        let device = bench.place(kind, 200, 0, "Z1", "", &format!("model={model}"));
        bench.connect((vd, 0), (device, 0));
        bench.connect((vg, 0), (device, 1));
        bench.ground((device, 2));
        for terminal in 0..extra_terminals {
            bench.ground((device, 3 + terminal));
        }
        bench.ground((vd, 1));
        bench.ground((vg, 1));
        let netlist = bench.netlist();
        assert!(
            netlist
                .lines()
                .any(|line| line.split_whitespace().any(|token| token == model)),
            "{model} should reach the deck:\n{netlist}"
        );
        assert!(
            !netlist.to_ascii_uppercase().contains(".MODEL"),
            "the deck should carry no card:\n{netlist}"
        );
        solve_op(&netlist);
    }
}

#[test]
fn vdmos_bench_solves_op() {
    let mut bench = Bench::new();
    let vd = bench.place(ComponentType::VoltageSource, 0, 0, "VD", "5", "");
    let vg = bench.place(ComponentType::VoltageSource, 0, 200, "VG", "5", "");
    let m = bench.place(ComponentType::NVdmos, 200, 0, "M1", "", "");
    bench.connect((vd, 0), (m, 0)); // drain
    bench.connect((vg, 0), (m, 1)); // gate
    bench.ground((m, 2)); // source
    bench.ground((m, 3)); // bulk
    bench.ground((vd, 1));
    bench.ground((vg, 1));
    solve_op(&bench.netlist());
}

#[test]
fn soi_mosfet_bench_solves_op() {
    let mut bench = Bench::new();
    let vd = bench.place(ComponentType::VoltageSource, 0, 0, "VD", "1.5", "");
    let vg = bench.place(ComponentType::VoltageSource, 0, 200, "VG", "1", "");
    let m = bench.place(ComponentType::NmosSoi, 200, 0, "M1", "", "");
    bench.connect((vd, 0), (m, 0)); // drain
    bench.connect((vg, 0), (m, 1)); // gate
    bench.ground((m, 2)); // source
    bench.ground((m, 3)); // back gate E
    bench.ground((m, 4)); // body contact P
    bench.ground((vd, 1));
    bench.ground((vg, 1));
    solve_op(&bench.netlist());
}

#[test]
fn substrate_bjt_bench_solves_op() {
    let mut bench = Bench::new();
    let vc = bench.place(ComponentType::VoltageSource, 0, 0, "VC", "3", "");
    let vb = bench.place(ComponentType::VoltageSource, 0, 200, "VB", "0.7", "");
    let q = bench.place(ComponentType::NpnBjt4, 200, 0, "Q1", "", "");
    bench.connect((vc, 0), (q, 0)); // collector
    bench.connect((vb, 0), (q, 1)); // base
    bench.ground((q, 2)); // emitter
    bench.ground((q, 3)); // substrate
    bench.ground((vc, 1));
    bench.ground((vb, 1));
    solve_op(&bench.netlist());
}

/// A self-heating transistor runs only on a card that gives it a thermal
/// resistance, so the bench binds one.
#[test]
fn thermal_vbic_bjt_bench_solves_op() {
    let mut bench = Bench::new();
    let vc = bench.place(ComponentType::VoltageSource, 0, 0, "VC", "3", "");
    let vb = bench.place(ComponentType::VoltageSource, 0, 200, "VB", "0.7", "");
    let q = bench.place(ComponentType::NpnBjt5, 200, 0, "Q1", "QTHERMAL", "");
    bench.connect((vc, 0), (q, 0)); // collector
    bench.connect((vb, 0), (q, 1)); // base
    bench.ground((q, 2)); // emitter
    bench.ground((q, 3)); // substrate
    bench.ground((q, 4)); // thermal node at ambient
    bench.ground((vc, 1));
    bench.ground((vb, 1));
    let netlist = bench
        .netlist()
        .replace("\n.end", "\n.model QTHERMAL NPN (LEVEL=4 RTH=300)\n.end");
    assert!(netlist.contains("QTHERMAL NPN"), "{netlist}");
    solve_op(&netlist);
}

#[test]
fn diode_default_model_bench_solves_op() {
    let mut bench = Bench::new();
    let v = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "0.7", "");
    let d = bench.place(ComponentType::Diode, 200, 0, "D1", "", "");
    bench.connect((v, 0), (d, 0));
    bench.ground((d, 1));
    bench.ground((v, 1));
    solve_op(&bench.netlist());
}

#[test]
fn saturable_inductor_bench_solves_op() {
    let mut bench = Bench::new();
    let v = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "1", "");
    let r = bench.place(ComponentType::Resistor, 200, 0, "R1", "10", "");
    let l = bench.place(ComponentType::SaturableInductor, 400, 0, "L1", "1m", "");
    bench.connect((v, 0), (r, 0));
    bench.connect((r, 1), (l, 0));
    bench.ground((l, 1));
    bench.ground((v, 1));
    solve_op(&bench.netlist());
}

#[test]
fn iswitch_bench_solves_op() {
    let mut bench = Bench::new();
    let vmain = bench.place(ComponentType::VoltageSource, 0, 0, "VMAIN", "5", "");
    let w = bench.place(ComponentType::ISwitch, 200, 0, "W1", "", "");
    let rload = bench.place(ComponentType::Resistor, 400, 0, "RLOAD", "100", "");
    // Control loop: drive a current through the sense-coil pins.
    let vctrl = bench.place(ComponentType::VoltageSource, 0, 300, "VCTRL", "1", "");
    let rctrl = bench.place(ComponentType::Resistor, 400, 300, "RCTRL", "100", "");
    bench.connect((vmain, 0), (w, 0));
    bench.connect((w, 1), (rload, 0));
    bench.ground((rload, 1));
    bench.ground((vmain, 1));
    bench.connect((vctrl, 0), (w, 2)); // coil c+
    bench.connect((w, 3), (rctrl, 0)); // coil c- -> return resistor
    bench.ground((rctrl, 1));
    bench.ground((vctrl, 1));
    solve_op(&bench.netlist());
}

#[test]
fn ccvs_and_cccs_bench_solves_op() {
    let mut bench = Bench::new();
    let v = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "1", "");
    let rc = bench.place(ComponentType::Resistor, 200, 0, "RC", "1k", "");
    let h = bench.place(ComponentType::Ccvs, 400, 0, "H1", "100", "");
    let rl = bench.place(ComponentType::Resistor, 600, 0, "RL", "1k", "");
    // Control loop: V1 -> RC -> control pins (synthesized sense source).
    bench.connect((v, 0), (rc, 0));
    bench.connect((rc, 1), (h, 2)); // C+
    bench.ground((h, 3)); // C-
    bench.ground((v, 1));
    // Output loop.
    bench.connect((h, 0), (rl, 0)); // O+
    bench.ground((h, 1)); // O-
    bench.ground((rl, 1));

    let f = bench.place(ComponentType::Cccs, 400, 300, "F1", "2.5", "");
    let v2 = bench.place(ComponentType::VoltageSource, 0, 300, "V2", "1", "");
    let rc2 = bench.place(ComponentType::Resistor, 200, 300, "RC2", "1k", "");
    let rl2 = bench.place(ComponentType::Resistor, 600, 300, "RL2", "1k", "");
    bench.connect((v2, 0), (rc2, 0));
    bench.connect((rc2, 1), (f, 2));
    bench.ground((f, 3));
    bench.ground((v2, 1));
    bench.connect((f, 0), (rl2, 0));
    bench.ground((f, 1));
    bench.ground((rl2, 1));
    solve_op(&bench.netlist());
}

/// A current-controlled source with no controlling element of its own is
/// written beside a 0 V sense source, `VSENSE_H1` for `H1`. A source drawn
/// `SENSE_H1` is written under that name too, so the deck holds two cards of
/// one name and the engine refuses it. The design check reads the same names
/// and refuses the run first.
#[test]
fn a_source_written_as_a_sense_source_is_refused_before_the_run() {
    let mut bench = Bench::new();
    let v = bench.place(ComponentType::VoltageSource, 0, 0, "SENSE_H1", "1", "");
    let rc = bench.place(ComponentType::Resistor, 200, 0, "RC", "1k", "");
    let h = bench.place(ComponentType::Ccvs, 400, 0, "H1", "100", "");
    let rl = bench.place(ComponentType::Resistor, 600, 0, "RL", "1k", "");
    bench.connect((v, 0), (rc, 0));
    bench.connect((rc, 1), (h, 2));
    bench.ground((h, 3));
    bench.ground((v, 1));
    bench.connect((h, 0), (rl, 0));
    bench.ground((h, 1));
    bench.ground((rl, 1));

    let netlist = bench.netlist();
    let cards = netlist
        .lines()
        .filter(|line| line.split_whitespace().next() == Some("VSENSE_H1"))
        .count();
    assert_eq!(cards, 2, "{netlist}");
    assert!(
        matches!(
            rspice_core::netlist::Netlist::parse(&netlist),
            Err(rspice_core::netlist::ParseError::DuplicateName { .. })
        ),
        "{netlist}"
    );

    let views = std::collections::HashMap::<
        String,
        rspice_design::schematic::document::SchematicDocument,
    >::new();
    let hierarchy = rspice_design::hierarchy::HierarchySource::from_buffers(&views);
    let root = rspice_design_model::cell_view::CellViewRef::new("work", "top", "schematic");
    assert!(
        crate::preparation::check_generated_design(
            &bench.state,
            &root,
            &hierarchy,
            rspice_design::drc::DrcConfig::default(),
        )
        .is_err(),
        "the design check passes a deck the engine refuses:\n{netlist}"
    );
    let findings = rspice_design::drc::run_check_with_hierarchy(
        &bench.state,
        &hierarchy,
        rspice_design::drc::DrcConfig::default(),
    );
    let duplicates = findings
        .violations()
        .iter()
        .filter(|finding| {
            finding.violation_type == rspice_design::drc::DrcViolationType::DuplicateName
        })
        .map(|finding| finding.message.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        duplicates,
        ["SENSE_H1 and H1's sense source are both written VSENSE_H1"]
    );
}

/// A voltage source with a series `rs` is written behind that resistor, on a
/// node of its own. Two sources drawn across `in` and ground are a loop of
/// sources alone only where neither has one: the design check builds its
/// branches as the deck writes them, so it passes the deck the engine solves
/// and refuses the one the engine refuses.
#[test]
fn a_source_behind_its_series_resistance_closes_no_source_loop() {
    let across = |series: &str| {
        let mut bench = Bench::new();
        let v1 = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "1", "");
        let v2 = bench.place(ComponentType::VoltageSource, 200, 0, "V2", "1.2", series);
        bench.connect((v1, 0), (v2, 0));
        bench.label((v1, 0), "in");
        bench.ground((v1, 1));
        bench.ground((v2, 1));
        bench
    };
    let views = std::collections::HashMap::<
        String,
        rspice_design::schematic::document::SchematicDocument,
    >::new();
    let hierarchy = rspice_design::hierarchy::HierarchySource::from_buffers(&views);
    let root = rspice_design_model::cell_view::CellViewRef::new("work", "top", "schematic");
    let loops = |bench: &Bench| {
        rspice_design::drc::run_check_with_hierarchy(
            &bench.state,
            &hierarchy,
            rspice_design::drc::DrcConfig::default(),
        )
        .violations()
        .iter()
        .filter(|finding| {
            finding.violation_type == rspice_design::drc::DrcViolationType::SourceToSource
        })
        .map(|finding| finding.message.clone())
        .collect::<Vec<_>>()
    };
    let gate = |bench: &Bench| {
        crate::preparation::check_generated_design(
            &bench.state,
            &root,
            &hierarchy,
            rspice_design::drc::DrcConfig::default(),
        )
    };

    let behind = across("rs=50");
    let netlist = behind.netlist();
    assert!(loops(&behind).is_empty(), "{:?}\n{netlist}", loops(&behind));
    assert!(
        gate(&behind).is_ok(),
        "{:?}\n{netlist}",
        gate(&behind).err()
    );
    solve_op(&netlist);

    let ideal = across("");
    assert_eq!(loops(&ideal).len(), 1, "{:?}", loops(&ideal));
    assert!(gate(&ideal).is_err(), "{}", ideal.netlist());
}

/// A current-controlled source may name its controlling element by the name
/// drawn on it. The deck writes a source drawn `sense` as `Vsense`, so the
/// reference has to follow: in the plain card, and in the behavioural form a
/// limit lowers it to, whose expression reads the current as `i(...)`.
#[test]
fn a_controlling_source_named_as_drawn_solves() {
    let mut bench = Bench::new();
    let sense = bench.place(ComponentType::VoltageSource, 0, 0, "sense", "1", "");
    let rc = bench.place(ComponentType::Resistor, 200, 0, "RC", "1k", "");
    bench.connect((sense, 0), (rc, 0));
    bench.ground((rc, 1));
    bench.ground((sense, 1));

    let f = bench.place(ComponentType::Cccs, 400, 300, "F1", "2.5", "vref=sense");
    let rf = bench.place(ComponentType::Resistor, 600, 300, "RF", "1k", "");
    bench.connect((f, 0), (rf, 0));
    bench.ground((f, 1));
    bench.ground((rf, 1));

    let h = bench.place(
        ComponentType::Ccvs,
        400,
        600,
        "H1",
        "100",
        "vref=sense vmax=10",
    );
    let rh = bench.place(ComponentType::Resistor, 600, 600, "RH", "1k", "");
    bench.connect((h, 0), (rh, 0));
    bench.ground((h, 1));
    bench.ground((rh, 1));

    let netlist = bench.netlist();
    assert!(
        netlist
            .lines()
            .any(|line| line.starts_with("F1 ") && line.contains(" Vsense ")),
        "{netlist}"
    );
    assert!(netlist.contains("i(Vsense)"), "{netlist}");
    solve_op(&netlist);
}

/// The final value of each requested quantity after a short transient, found
/// under the very name it was requested by. A request the deck cannot answer
/// fails the run or comes back absent, and either fails the caller.
fn final_values(netlist: &str, requests: &[String]) -> Vec<f64> {
    let end = netlist
        .to_ascii_lowercase()
        .rfind("\n.end")
        .expect("the deck ends with .end");
    let deck = format!(
        "{}\n.save {}{}",
        &netlist[..end],
        requests.join(" "),
        &netlist[end..]
    );
    let result = run_spec_request(
        &EngineBridge::new(),
        AnalysisSpec::Transient {
            stop_time: 1e-6,
            step_time: 1e-7,
            start_time: 0.0,
            max_timestep: None,
            uic: false,
        },
        SpecExecutionOptions::default(),
        &deck,
        None,
        &ResolvedExecutionDependencies::default(),
        &rspice_core::abort_signal::NoAbort,
    );
    let Ok(crate::results::SimulationResult::Transient { waveforms, .. }) = result else {
        panic!("transient solve failed: {result:?}\ndeck:\n{deck}");
    };
    requests
        .iter()
        .map(|request| {
            let bare = request
                .strip_prefix("V(")
                .and_then(|inner| inner.strip_suffix(')'))
                .unwrap_or(request);
            waveforms
                .values()
                .find(|waveform| {
                    waveform.name.eq_ignore_ascii_case(request)
                        || waveform.name.eq_ignore_ascii_case(bare)
                })
                .and_then(|waveform| waveform.y_values.read_whole().unwrap().last().copied())
                .unwrap_or_else(|| {
                    panic!(
                        "{request} is absent from {:?}\ndeck:\n{deck}",
                        waveforms.keys().collect::<Vec<_>>()
                    )
                })
        })
        .collect()
}

/// A VCVS with an output limit is written as the behavioural source `B1`, and
/// the engine knows it by that name alone. A current probe on it asks for that
/// element; asked for as drawn, it names a source the deck does not have.
#[test]
fn a_current_probe_on_a_limited_vcvs_reads_the_behavioural_source() {
    let mut bench = Bench::new();
    let v = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "1", "");
    let e = bench.place(ComponentType::Vcvs, 400, 0, "E1", "2", "vmax=10 vmin=-10");
    let load = bench.place(ComponentType::Resistor, 600, 0, "RL", "1k", "");
    bench.connect((v, 0), (e, 2));
    bench.ground((e, 3));
    bench.ground((v, 1));
    bench.connect((e, 0), (load, 0));
    bench.ground((e, 1));
    bench.ground((load, 1));

    let probed = bench.state.document().components[e].written_element_name();
    let current = final_values(&bench.netlist(), &[format!("I({probed})")])[0];

    // 2 V across 1 kΩ, delivered out of the source's positive terminal.
    assert!(
        (current.abs() - 2e-3).abs() < 1e-9,
        "I({probed}) = {current}"
    );
}

/// A cell instance drawn `amp`, holding a divider whose midpoint is the net
/// `n1` and whose lower leg is a resistor drawn `load`. The deck writes them
/// `Xamp` and `Rload`, and the engine scopes the inside of the cell by the
/// written instance name.
fn amp_divider() -> (
    rspice_design::schematic::owned::Schematic,
    std::collections::HashMap<String, Schematic>,
) {
    use rspice_design::schematic::component::LibraryCellInstance;
    use rspice_design::schematic::net_label::NetLabel;

    let mut amp = Bench::new();
    let port = amp.place(ComponentType::Port, 0, 0, "", "IN", "");
    let upper = amp.place(ComponentType::Resistor, 200, 0, "R1", "1k", "");
    let lower = amp.place(ComponentType::Resistor, 400, 0, "load", "1k", "");
    amp.connect((port, 0), (upper, 0));
    amp.connect((upper, 1), (lower, 0));
    amp.ground((lower, 1));
    let midpoint = amp.terminal(upper, 1);
    amp.state
        .document_mut_for_test()
        .net_labels
        .push(NetLabel::new(90, midpoint, "n1"));

    let mut top = Bench::new();
    let source = top.place(ComponentType::VoltageSource, 0, 0, "V1", "2", "");
    let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
    binding.terminal_order = vec!["IN".to_owned()];
    let instance = top.state.add_library_cell_component(
        crate::netlist_gen::test_placement(Point::new(400, 0)),
        binding,
    );
    let instance = top
        .state
        .document()
        .components
        .iter()
        .position(|component| component.id == instance)
        .expect("placed instance");
    top.state.document_mut_for_test().components[instance].name = "amp".to_owned();
    top.next_id = 100;
    top.connect((source, 0), (instance, 0));
    top.ground((source, 1));

    (
        top.state,
        std::collections::HashMap::from([("work/amp/schematic".to_owned(), amp.state)]),
    )
}

/// End to end through the real netlist and engine: the inside of a cell drawn
/// without its `X` is read through the app's own addressing of the drawn path.
#[test]
fn a_cell_drawn_without_its_prefix_is_read_through_its_drawn_path() {
    use rspice_vocabulary::hierarchy_path::{InstancePath, OccurrenceProbeSpelling, ProbeTarget};

    let (top, buffers) = amp_divider();
    let hierarchy = rspice_design::hierarchy::HierarchySource::from_buffers(&buffers);
    let generated = crate::netlist_gen::generate_netlist_hierarchical(
        &top,
        &[],
        &hierarchy,
        &crate::netlist_gen::NetlistSourceData::fixture(),
    );
    assert!(
        generated.errors.is_empty(),
        "{:?}\n{}",
        generated.errors,
        generated.netlist
    );

    let node = ProbeTarget::parse("/amp/n1")
        .expect("drawn probe")
        .engine_name()
        .expect("engine node name");
    let load = &buffers["work/amp/schematic"].document().components[2];
    let current = OccurrenceProbeSpelling::for_element(
        &InstancePath::parse("/amp").expect("drawn occurrence"),
        'I',
        &load.name,
        &load.written_element_name(),
    )
    .expect("an ASCII occurrence spells");
    assert_eq!(current.display(), "I(/amp/load)");
    let values = final_values(
        &generated.netlist,
        &[format!("V({node})"), current.engine().to_owned()],
    );

    assert!((values[0] - 1.0).abs() < 1e-9, "V({node}) = {}", values[0]);
    assert!(
        (values[1].abs() - 1e-3).abs() < 1e-12,
        "{} = {}",
        current.engine(),
        values[1]
    );
}

/// Two copies of a divider cell, `amp1` and `amp2`, each fed 2 V at its
/// `IN`: inside, `R1` 1k from `IN` to `n1` and `load` 1k from `n1` to ground.
fn two_dividers() -> (
    rspice_design::schematic::owned::Schematic,
    std::collections::HashMap<String, Schematic>,
) {
    use rspice_design::schematic::component::LibraryCellInstance;

    let mut amp = Bench::new();
    let port = amp.place(ComponentType::Port, 0, 0, "", "IN", "");
    let upper = amp.place(ComponentType::Resistor, 200, 0, "R1", "1k", "");
    let lower = amp.place(ComponentType::Resistor, 400, 0, "load", "1k", "");
    amp.connect((port, 0), (upper, 0));
    amp.connect((upper, 1), (lower, 0));
    amp.ground((lower, 1));
    amp.label((upper, 1), "n1");

    let mut top = Bench::new();
    for (row, name) in ["amp1", "amp2"].into_iter().enumerate() {
        let y = row as i32 * 400;
        let source = top.place(
            ComponentType::VoltageSource,
            0,
            y,
            &format!("V{row}"),
            "2",
            "",
        );
        let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
        binding.terminal_order = vec!["IN".to_owned()];
        let id = top.state.add_library_cell_component(
            crate::netlist_gen::test_placement(Point::new(400, y)),
            binding,
        );
        let instance = top
            .state
            .document()
            .components
            .iter()
            .position(|component| component.id == id)
            .expect("placed instance");
        name.clone_into(&mut top.state.document_mut_for_test().components[instance].name);
        top.next_id += 100;
        top.connect((source, 0), (instance, 0));
        top.ground((source, 1));
    }
    (
        top.state,
        std::collections::HashMap::from([("work/amp/schematic".to_owned(), amp.state)]),
    )
}

/// A part swept in one copy of a cell is set in that copy only: `/amp1/R1`
/// at 1k and 3k moves `amp1`'s midpoint to 1 V and 0.5 V, while `amp2`'s
/// stays at 1 V at every point, and neither drawing changes.
#[test]
fn a_part_swept_in_one_copy_of_a_cell_leaves_the_other_copy_as_drawn() {
    use rspice_simulation_contract::run_set::PartSweep;
    use rspice_vocabulary::hierarchy_path::{InstancePath, ProbeTarget};

    let (top, buffers) = two_dividers();
    let hierarchy = rspice_design::hierarchy::HierarchySource::from_buffers(&buffers);
    let root_view = rspice_design_model::cell_view::CellViewRef::new("work", "top", "schematic");
    let routes = crate::netlist_gen::PartSweepRoutes::resolve(
        &[PartSweep {
            dimension_id: "sweep-r1".to_owned(),
            part: InstancePath::parse("/amp1/R1").expect("a path"),
            parameter: "value".to_owned(),
            deck_name: "rspice_sweep_1".to_owned(),
        }],
        top.document(),
        &root_view,
        &hierarchy,
        &rspice_design::stimulus_library::test_choice::TestStimuli::drawn(
            rspice_design::stimulus_library::library::StimulusLibrary::empty(),
        ),
    )
    .expect("the part is in the design");
    let generated = crate::netlist_gen::generate_run_netlist(
        &top,
        &[],
        &hierarchy,
        &[],
        &root_view,
        &crate::netlist_gen::NetlistSourceData::fixture(),
        Some(&routes),
    );
    assert!(
        generated.errors.is_empty(),
        "{:?}\n{}",
        generated.errors,
        generated.netlist
    );
    assert_eq!(
        buffers["work/amp/schematic"].document().components[1].value,
        "1k"
    );
    let node = |path: &str| {
        ProbeTarget::parse(path)
            .expect("drawn probe")
            .engine_name()
            .expect("engine node name")
    };
    for (value, swept) in [("1k", 1.0), ("3k", 0.5)] {
        let deck = crate::netlist_preparation::splice_before_terminal_end_card(
            &generated.netlist,
            &format!(".param rspice_sweep_1={value}"),
        );
        let values = final_values(
            &deck,
            &[
                format!("V({})", node("/amp1/n1")),
                format!("V({})", node("/amp2/n1")),
            ],
        );
        assert!(
            (values[0] - swept).abs() < 1e-9,
            "R1 = {value}: amp1 n1 = {}\n{deck}",
            values[0]
        );
        assert!(
            (values[1] - 1.0).abs() < 1e-9,
            "R1 = {value}: amp2 n1 = {}\n{deck}",
            values[1]
        );
    }
}

/// A source following a stimulus swept over three rise times is driven at
/// each: the line is the stimulus's, with the deck parameter where its rise
/// time stands, and a ramp to 1 V read 1 us in rises to 1 V, 0.5 V and
/// 0.25 V. The stimulus keeps the rise time it holds.
#[test]
fn a_followers_rise_time_swept_over_three_values_drives_three_ramps() {
    use rspice_design::stimulus_library::definition::StimulusDefinition;
    use rspice_design::stimulus_library::library::StimulusLibrary;
    use rspice_simulation_contract::run_set::PartSweep;
    use rspice_vocabulary::hierarchy_path::InstancePath;

    let mut ramp = StimulusDefinition::new("ramp", ComponentType::VoltageSourcePulse, || 42)
        .expect("a stimulus");
    ramp.value = "0".to_owned();
    ramp.params = "v2=1 td=0 tr=1u tf=1u pw=10u per=20u".to_owned();
    let mut bench = Bench::new();
    let source = bench.place(ComponentType::VoltageSourcePulse, 0, 0, "V1", "", "");
    let load = bench.place(ComponentType::Resistor, 200, 0, "R1", "1k", "");
    bench.connect((source, 0), (load, 0));
    bench.ground((source, 1));
    bench.ground((load, 1));
    bench.label((source, 0), "out");
    ramp.use_on(&mut bench.state.document_mut_for_test().components[source])
        .expect("the source uses the stimulus");
    let mut stimuli = StimulusLibrary::default();
    stimuli.insert(ramp).expect("the library takes it");

    let buffers = std::collections::HashMap::<String, Schematic>::new();
    let hierarchy = rspice_design::hierarchy::HierarchySource::from_buffers(&buffers);
    let root_view = rspice_design_model::cell_view::CellViewRef::new("work", "top", "schematic");
    let routes = crate::netlist_gen::PartSweepRoutes::resolve(
        &[PartSweep {
            dimension_id: "sweep-tr".to_owned(),
            part: InstancePath::parse("/V1").expect("a path"),
            parameter: "tr".to_owned(),
            deck_name: "rspice_sweep_1".to_owned(),
        }],
        bench.state.document(),
        &root_view,
        &hierarchy,
        &rspice_design::stimulus_library::test_choice::TestStimuli::drawn(&stimuli),
    )
    .expect("the follower holds its stimulus's rise time");
    let source_data =
        NetlistSourceData::project(&crate::netlist_gen::FixtureSourceFiles, None, &stimuli);
    let generated = crate::netlist_gen::generate_run_netlist(
        &bench.state,
        &[],
        &hierarchy,
        &[],
        &root_view,
        &source_data,
        Some(&routes),
    );
    assert!(
        generated.errors.is_empty(),
        "{:?}\n{}",
        generated.errors,
        generated.netlist
    );
    let line = generated
        .netlist
        .lines()
        .find(|line| line.starts_with("V1 "))
        .expect("the source's line");
    assert!(
        line.contains("PULSE(0 1 0 {rspice_sweep_1} 1u 10u 20u)"),
        "{line}"
    );
    assert!(
        generated.netlist.contains(".param rspice_sweep_1=1u"),
        "the deck's own value is the stimulus's:\n{}",
        generated.netlist
    );
    for (rise, level) in [("0.5u", 1.0), ("2u", 0.5), ("4u", 0.25)] {
        let deck = crate::netlist_preparation::splice_before_terminal_end_card(
            &generated.netlist,
            &format!(".param rspice_sweep_1={rise}"),
        );
        let values = final_values(&deck, &["V(out)".to_owned()]);
        assert!(
            (values[0] - level).abs() < 1e-6,
            "rise time {rise}: V(out) = {}\n{deck}",
            values[0]
        );
    }
    assert_eq!(
        stimuli.by_name("ramp").expect("kept").params,
        "v2=1 td=0 tr=1u tf=1u pw=10u per=20u"
    );
}

/// A sweep of a part that is gone is refused naming the part.
#[test]
fn a_sweep_of_a_part_that_is_gone_is_refused_naming_it() {
    use rspice_simulation_contract::run_set::PartSweep;
    use rspice_vocabulary::hierarchy_path::InstancePath;

    let (top, buffers) = two_dividers();
    let hierarchy = rspice_design::hierarchy::HierarchySource::from_buffers(&buffers);
    let refusal = crate::netlist_gen::PartSweepRoutes::resolve(
        &[PartSweep {
            dimension_id: "sweep-r9".to_owned(),
            part: InstancePath::parse("/amp2/R9").expect("a path"),
            parameter: "value".to_owned(),
            deck_name: "rspice_sweep_1".to_owned(),
        }],
        top.document(),
        &rspice_design_model::cell_view::CellViewRef::new("work", "top", "schematic"),
        &hierarchy,
        &rspice_design::stimulus_library::test_choice::TestStimuli::drawn(
            rspice_design::stimulus_library::library::StimulusLibrary::empty(),
        ),
    )
    .expect_err("R9 is not in the design");
    assert_eq!(refusal.dimension_id, "sweep-r9");
    assert_eq!(refusal.message, "R9 is not in the design any more.");
}

/// Every card the deck writes is parsed under the name the authority gives
/// its component, whatever the drawing called it: a prefix added, a source
/// lowered to a behavioural card, a reference resolved to what it names.
#[test]
fn every_element_is_parsed_under_its_written_name() {
    let mut bench = Bench::new();
    let sense = bench.place(ComponentType::VoltageSource, 0, 0, "sense", "1", "");
    let misnamed = bench.place(ComponentType::Resistor, 200, 0, "C4", "1k", "");
    let unnamed = bench.place(ComponentType::Resistor, 400, 0, "", "1k", "");
    bench.connect((sense, 0), (misnamed, 0));
    bench.connect((misnamed, 1), (unnamed, 0));
    bench.ground((unnamed, 1));
    bench.ground((sense, 1));
    for (row, (kind, name, params)) in [
        (ComponentType::Vcvs, "E1", "vmax=5"),
        (ComponentType::Vcvs, "E2", ""),
        (ComponentType::Vccs, "G3", "poly=\"0,1m\""),
        (ComponentType::Ccvs, "H4", "vref=sense vmin=-5"),
        (ComponentType::Cccs, "F5", "vref=sense"),
    ]
    .into_iter()
    .enumerate()
    {
        let y = 300 * (row as i32 + 1);
        let source = bench.place(kind, 400, y, name, "2", params);
        let load = bench.place(
            ComponentType::Resistor,
            600,
            y,
            &format!("RL{row}"),
            "1k",
            "",
        );
        bench.connect((source, 0), (load, 0));
        bench.ground((source, 1));
        bench.ground((load, 1));
        if matches!(kind, ComponentType::Vcvs | ComponentType::Vccs) {
            bench.connect((sense, 0), (source, 2));
            bench.ground((source, 3));
        }
    }
    let rails = bench.place(
        ComponentType::OpAmp,
        400,
        2000,
        "U1",
        "1e5",
        "vmax=3 vmin=-3",
    );
    let rail_load = bench.place(ComponentType::Resistor, 600, 2000, "RU", "1k", "");
    bench.connect((sense, 0), (rails, 0));
    bench.ground((rails, 1));
    bench.connect((rails, 2), (rail_load, 0));
    bench.ground((rail_load, 1));

    let netlist = bench.netlist();
    let parsed = rspice_core::netlist::Netlist::parse(&netlist).expect("the deck parses");
    for component in bench.state.document().components.iter() {
        if component.kind == ComponentType::Ground {
            continue;
        }
        let written = component.written_element_name();
        assert!(
            parsed
                .elements
                .iter()
                .any(|element| element.name.eq_ignore_ascii_case(&written)),
            "{} drawn {:?} is not the element {written}:\n{netlist}",
            component.kind.display_name(),
            component.name
        );
    }
    solve_op(&netlist);
}

#[test]
fn lossy_ltra_line_bench_solves_op() {
    let mut bench = Bench::new();
    let v = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "1", "");
    let rs = bench.place(ComponentType::Resistor, 200, 0, "RS", "50", "");
    let line = bench.place(
        ComponentType::LossyTransmissionLine,
        400,
        0,
        "O1",
        "",
        "r=12.45 l=8.972n c=0.468p len=16",
    );
    let rl = bench.place(ComponentType::Resistor, 600, 0, "RL", "75", "");
    bench.connect((v, 0), (rs, 0));
    bench.connect((rs, 1), (line, 0)); // a+
    bench.ground((line, 1)); // a-
    bench.connect((line, 2), (rl, 0)); // b+
    bench.ground((line, 3)); // b-
    bench.ground((rl, 1));
    bench.ground((v, 1));
    solve_op(&bench.netlist());
}

#[test]
fn lossy_txl_line_bench_solves_op() {
    let mut bench = Bench::new();
    let v = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "1", "");
    let line = bench.place(
        ComponentType::LossyTransmissionLine,
        200,
        0,
        "O1",
        "",
        "r=1 l=1n g=1u c=1p len=1",
    );
    let rl = bench.place(ComponentType::Resistor, 400, 0, "RL", "50", "");
    bench.connect((v, 0), (line, 0));
    bench.ground((line, 1));
    bench.connect((line, 2), (rl, 0));
    bench.ground((line, 3));
    bench.ground((rl, 1));
    bench.ground((v, 1));
    solve_op(&bench.netlist());
}

#[test]
fn coupled_cpl_line_bench_solves_op() {
    let mut bench = Bench::new();
    let v = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "1", "");
    let line = bench.place(ComponentType::CoupledTransmissionLine, 200, 0, "P1", "", "");
    let r1 = bench.place(ComponentType::Resistor, 400, 0, "R1", "50", "");
    let r2 = bench.place(ComponentType::Resistor, 400, 200, "R2", "50", "");
    let r3 = bench.place(ComponentType::Resistor, 0, 300, "R3", "50", "");
    bench.connect((v, 0), (line, 0)); // a1
    bench.connect((line, 1), (r3, 0)); // a2 -> local termination
    bench.ground((r3, 1));
    bench.ground((line, 2)); // near reference
    bench.connect((line, 3), (r1, 0)); // b1
    bench.connect((line, 4), (r2, 0)); // b2
    bench.ground((r1, 1));
    bench.ground((r2, 1));
    bench.ground((line, 5)); // far reference
    bench.ground((v, 1));
    solve_op(&bench.netlist());
}

#[test]
fn memristor_bench_solves_tran() {
    // The TEAM memristor carries a hidden state node whose steady-state row is
    // degenerate at the default exponents, so the core gauges it to XON at the
    // operating point. That makes the palette device start from a real DC
    // solve, without UIC.
    let mut bench = Bench::new();
    let v = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "0.2", "");
    let mr = bench.place(ComponentType::Memristor, 200, 0, "MR1", "", "");
    bench.connect((v, 0), (mr, 0));
    bench.ground((mr, 1));
    bench.ground((v, 1));
    solve_tran_with_uic(&bench.netlist(), 1e-7, 1e-9, false);
}

/// The engine files a memristor under its card's keyword, so a current probe
/// built from the component asks for `I(YMEMRISTOR!MR1)`. The drawn `MR1`
/// would name a MOSFET the deck does not hold.
#[test]
fn a_current_probe_on_a_memristor_reads_the_element_the_engine_files() {
    let mut bench = Bench::new();
    let v = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "0.2", "");
    let mr = bench.place(ComponentType::Memristor, 200, 0, "MR1", "", "");
    bench.connect((v, 0), (mr, 0));
    bench.ground((mr, 1));
    bench.ground((v, 1));

    let probed = bench.state.document().components[mr].engine_element_name();
    assert_eq!(probed, "YMEMRISTOR!MR1");
    let values = final_values(
        &bench.netlist(),
        &[format!("I({probed})"), "I(V1)".to_owned()],
    );

    // The source's branch current is the memristor's, entering at its
    // positive terminal.
    assert!(values[0].abs() > 1e-9, "I({probed}) = {}", values[0]);
    assert!(
        (values[0] + values[1]).abs() <= 1e-9 * values[0].abs(),
        "I({probed}) = {}, I(V1) = {}",
        values[0],
        values[1]
    );
}

#[test]
fn rf_port_bench_solves_op() {
    let mut bench = Bench::new();
    let port = bench.place(ComponentType::RfPort, 0, 0, "P1", "", "dc=2");
    let rl = bench.place(ComponentType::Resistor, 200, 0, "RL", "50", "");
    bench.connect((port, 0), (rl, 0));
    bench.ground((rl, 1));
    bench.ground((port, 1));
    solve_op(&bench.netlist());
}

/// A schematic RF Port has to be able to author a large-signal drive, and the
/// card it emits has to keep the generator behind the reference impedance.
/// Switching to the ngspice `portnum=` spelling to carry a power would move the
/// source onto the plane and change the circuit, so `P` carries it instead.
#[test]
fn rf_port_authors_an_available_power_drive_on_its_own_card() {
    let mut bench = Bench::new();
    let port = bench.place(
        ComponentType::RfPort,
        0,
        0,
        "P1",
        "",
        "port=1 z0=50 pwr=1m freq=1e9 phase=90",
    );
    let rl = bench.place(ComponentType::Resistor, 200, 0, "RL", "50", "");
    bench.connect((port, 0), (rl, 0));
    bench.ground((rl, 1));
    bench.ground((port, 1));

    let netlist = bench.netlist();
    let card = netlist
        .lines()
        .find(|line| line.trim_start().starts_with("P1 "))
        .unwrap_or_else(|| panic!("no P1 card in:\n{netlist}"));
    for expected in ["PORT=1", "Z0=50", "PWR=1m", "FREQ=1e9", "PHASE=90"] {
        assert!(card.contains(expected), "{expected} missing from `{card}`");
    }

    solve_op(&netlist);
}

/// Frequency and phase describe a drive; with no power there is none to
/// describe, and emitting them would make the card claim a generator the
/// schematic never asked for.
#[test]
fn rf_port_omits_drive_timing_when_no_power_is_set() {
    let mut bench = Bench::new();
    let port = bench.place(
        ComponentType::RfPort,
        0,
        0,
        "P1",
        "",
        "port=1 z0=50 freq=1e9 phase=90",
    );
    let rl = bench.place(ComponentType::Resistor, 200, 0, "RL", "50", "");
    bench.connect((port, 0), (rl, 0));
    bench.ground((rl, 1));
    bench.ground((port, 1));

    let netlist = bench.netlist();
    let card = netlist
        .lines()
        .find(|line| line.trim_start().starts_with("P1 "))
        .unwrap_or_else(|| panic!("no P1 card in:\n{netlist}"));
    assert!(
        !card.contains("FREQ") && !card.contains("PHASE") && !card.contains("PWR"),
        "unpowered port still claims a drive: `{card}`"
    );
}

#[test]
fn placed_k_coupling_bench_solves_op() {
    let mut bench = Bench::new();
    let v = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "1", "");
    let r1 = bench.place(ComponentType::Resistor, 200, 0, "R1", "10", "");
    let l1 = bench.place(ComponentType::Inductor, 400, 0, "L1", "1m", "");
    let l2 = bench.place(ComponentType::Inductor, 400, 200, "L2", "1m", "");
    // Offset row so the connecting wire cannot chain through L2's other
    // terminal (horizontal wires merge any terminal lying on the segment).
    let r2 = bench.place(ComponentType::Resistor, 600, 300, "R2", "100", "");
    bench.place(
        ComponentType::CoupledInductor,
        600,
        0,
        "K1",
        "0.9",
        "inductors=\"L1 L2\"",
    );
    bench.connect((v, 0), (r1, 0));
    bench.connect((r1, 1), (l1, 0));
    bench.ground((l1, 1));
    bench.ground((v, 1));
    bench.connect((l2, 0), (r2, 0));
    bench.ground((r2, 1));
    bench.ground((l2, 1));
    solve_op(&bench.netlist());
}

#[test]
fn xspice_gain_and_limiter_bench_solves_op() {
    let mut bench = Bench::new();
    let v = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "1", "");
    let gain = bench.place(ComponentType::XspiceGain, 200, 0, "A1", "", "gain=2");
    let limiter = bench.place(ComponentType::XspiceLimiter, 400, 0, "A2", "", "");
    let rl = bench.place(ComponentType::Resistor, 600, 0, "RL", "1k", "");
    bench.connect((v, 0), (gain, 0));
    bench.connect((gain, 1), (limiter, 0));
    bench.connect((limiter, 1), (rl, 0));
    bench.ground((rl, 1));
    bench.ground((v, 1));
    solve_op(&bench.netlist());
}

#[test]
fn xspice_and_gate_bench_solves_tran_with_auto_bridges() {
    let mut bench = Bench::new();
    let va = bench.place(ComponentType::VoltageSource, 0, 0, "VA", "3.3", "");
    let vb = bench.place(ComponentType::VoltageSource, 0, 200, "VB", "3.3", "");
    let gate = bench.place(ComponentType::XspiceAndGate, 200, 0, "A1", "", "");
    let rl = bench.place(ComponentType::Resistor, 400, 0, "RL", "1k", "");
    bench.connect((va, 0), (gate, 0));
    bench.connect((vb, 0), (gate, 1));
    bench.connect((gate, 2), (rl, 0));
    bench.ground((rl, 1));
    bench.ground((va, 1));
    bench.ground((vb, 1));
    solve_tran(&bench.netlist(), 1e-7, 1e-9);
}

#[test]
fn xspice_dff_bench_solves_tran() {
    let mut bench = Bench::new();
    let vd = bench.place(ComponentType::VoltageSource, 0, 0, "VD", "3.3", "");
    let clk = bench.place(
        ComponentType::VoltageSourcePulse,
        0,
        200,
        "VCLK",
        "0",
        "v2=3.3 td=5n tr=1n tf=1n pw=20n per=40n",
    );
    let dff = bench.place(ComponentType::XspiceDFlipFlop, 200, 0, "A1", "", "");
    let rq = bench.place(ComponentType::Resistor, 400, 0, "RQ", "1k", "");
    let rqb = bench.place(ComponentType::Resistor, 400, 200, "RQB", "1k", "");
    bench.connect((vd, 0), (dff, 0));
    bench.connect((clk, 0), (dff, 1));
    bench.connect((dff, 2), (rq, 0));
    bench.connect((dff, 3), (rqb, 0));
    bench.ground((rq, 1));
    bench.ground((rqb, 1));
    bench.ground((vd, 1));
    bench.ground((clk, 1));
    solve_tran(&bench.netlist(), 2e-7, 1e-9);
}

#[test]
fn xspice_sr_latch_bench_solves_tran() {
    let mut bench = Bench::new();
    let vs = bench.place(ComponentType::VoltageSource, 0, 0, "VS", "3.3", "");
    let vr = bench.place(ComponentType::VoltageSource, 0, 200, "VR", "0", "");
    let ven = bench.place(ComponentType::VoltageSource, 0, 400, "VEN", "3.3", "");
    let latch = bench.place(ComponentType::XspiceSrLatch, 200, 0, "A1", "", "");
    let rq = bench.place(ComponentType::Resistor, 400, 0, "RQ", "1k", "");
    let rqb = bench.place(ComponentType::Resistor, 400, 200, "RQB", "1k", "");
    bench.connect((vs, 0), (latch, 0));
    bench.connect((vr, 0), (latch, 1));
    bench.connect((ven, 0), (latch, 2));
    bench.connect((latch, 3), (rq, 0));
    bench.connect((latch, 4), (rqb, 0));
    bench.ground((rq, 1));
    bench.ground((rqb, 1));
    bench.ground((vs, 1));
    bench.ground((vr, 1));
    bench.ground((ven, 1));
    solve_tran(&bench.netlist(), 1e-7, 1e-9);
}

#[test]
fn noise_current_source_bench_solves_tran() {
    let mut bench = Bench::new();
    let i = bench.place(ComponentType::CurrentSourceNoise, 0, 0, "I1", "", "");
    let r = bench.place(ComponentType::Resistor, 200, 0, "R1", "1k", "");
    bench.connect((i, 0), (r, 0));
    bench.ground((i, 1));
    bench.ground((r, 1));
    solve_tran(&bench.netlist(), 1e-5, 1e-7);
}

/// The deck writes every ground name as node 0, so V1 from `vdd` to a ground
/// symbol beside V2 from `vdd` to a `GND!` label is two sources across one
/// pair of nodes. The engine refuses that loop, as the source-to-source rule
/// does before it.
#[test]
fn sources_into_ground_and_into_a_ground_global_are_a_loop_the_engine_refuses() {
    let mut bench = Bench::new();
    let v1 = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "1", "");
    let v2 = bench.place(ComponentType::VoltageSource, 200, 0, "V2", "2", "");
    let load = bench.place(ComponentType::Resistor, 400, 0, "RL", "1k", "");
    bench.connect((v1, 0), (v2, 0));
    bench.connect((v2, 0), (load, 0));
    bench.ground((v1, 1));
    bench.ground((load, 1));
    bench.label((v2, 1), "GND!");
    let netlist = bench.netlist();
    let v2_card = netlist
        .lines()
        .find(|line| line.starts_with("V2 "))
        .expect("V2 is written");
    assert_eq!(v2_card.split_whitespace().nth(2), Some("0"), "{netlist}");

    let refused = run_spec_request(
        &EngineBridge::new(),
        AnalysisSpec::LegacyDcOp,
        SpecExecutionOptions::default(),
        &netlist,
        None,
        &ResolvedExecutionDependencies::default(),
        &rspice_core::abort_signal::NoAbort,
    )
    .expect_err("the engine refuses a loop of ideal sources");
    assert!(
        refused
            .to_string()
            .contains("loops of ideal voltage sources"),
        "{refused}\n{netlist}"
    );
}

/// V1 = 2 V into R1 = 1k over R2 = `{RLOAD}`, every ground drawn as a `GND!`
/// label, generated with `RLOAD = 1k`.
fn divider_returned_through_gnd_labels() -> String {
    let mut bench = Bench::new();
    let v1 = bench.place(ComponentType::VoltageSource, 0, 0, "V1", "2", "");
    let r1 = bench.place(ComponentType::Resistor, 200, 0, "R1", "1k", "");
    let r2 = bench.place(ComponentType::Resistor, 400, 0, "R2", "{RLOAD}", "");
    bench.connect((v1, 0), (r1, 0));
    bench.connect((r1, 1), (r2, 0));
    bench.label((r1, 1), "out");
    bench.label((v1, 1), "GND!");
    bench.label((r2, 1), "GND!");
    let netlist = bench.netlist_with_parameters(&[".param RLOAD=1k".to_owned()]);
    assert!(!netlist.to_ascii_uppercase().contains("GND!"), "{netlist}");
    netlist
}

/// Run an analysis form against `netlist` the way the simulate action does.
fn run_form(
    draft: rspice_simulation_contract::analysis_draft::AnalysisDraft,
    netlist: &str,
) -> Result<crate::results::SimulationResult, crate::error::SimulationError> {
    use crate::analysis_preparation::{AnalysisInputs, analysis_draft_spec};
    use rspice_results::analysis_result::AnalysisResult;
    use rspice_results::run::SimulationRun;

    let inputs: AnalysisInputs<'_, SimulationRun, AnalysisResult> = AnalysisInputs {
        sim_setup: &Default::default(),
        schematic: &Default::default(),
        selected_components: &Default::default(),
        selection_occurrence: None,
        runs: &[],
        active_run: None,
        project_revision: rspice_vocabulary::product::ObjectRevision::INITIAL,
        plan_payloads: &[],
    };
    let spec = analysis_draft_spec(&inputs, &draft).expect("the form builds a request");
    run_spec_request(
        &EngineBridge::new(),
        spec,
        SpecExecutionOptions::default(),
        netlist,
        None,
        &ResolvedExecutionDependencies::default(),
        &rspice_core::abort_signal::NoAbort,
    )
}

/// An output a form writes as an expression reads the drawn ground by any of
/// its names as node 0, as the deck is written: the transfer function to
/// `V(out,GND!)` is the one to `V(out)`. A node the deck lacks is still
/// refused.
#[test]
fn an_output_expression_naming_the_drawn_ground_reads_node_zero() {
    use crate::results::{SimulationResult, TransferFunctionScalar};
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    use rspice_simulation_contract::xf_draft::{XfConfig, XfDialogState};

    let netlist = divider_returned_through_gnd_labels();
    let transfer_to = |output: &str| {
        let draft = XfDialogState::from_config(&XfConfig {
            input_source: "V1".to_owned(),
            output_expression: output.to_owned(),
            input_resistance: false,
            output_resistance: false,
            ..XfConfig::default()
        });
        run_form(AnalysisDraft::TransferFunction(draft), &netlist)
    };
    // V(out) / V1 = RLOAD / (1k + RLOAD) is 1/2 at RLOAD = 1k.
    for output in ["V(out)", "V(out,GND!)", "V(out,ground)", "V(out,0)"] {
        let result = transfer_to(output);
        let Ok(SimulationResult::TransferFunction {
            gain: Some(TransferFunctionScalar::Finite(gain)),
            ..
        }) = &result
        else {
            panic!("{output}: {result:?}");
        };
        assert!((gain - 0.5).abs() < 1e-9, "{output}: gain = {gain}");
    }
    let refused = transfer_to("V(out,nowhere)").expect_err("a node the deck lacks is refused");
    assert!(refused.to_string().contains("nowhere"), "{refused}");
}

/// An S-parameter port the form states against the drawn ground, by the
/// `GND!` its labels name it, is a port to node 0, in the run and in the
/// `.sp` card the deck carries. A port to a node named `GND!` would be a port
/// to a node nothing else is wired to, and would measure an open.
#[test]
fn an_sp_port_against_the_drawn_ground_is_a_port_to_node_zero() {
    use crate::analysis_preparation::{
        AnalysisInputs, analysis_draft_spec, analysis_spec_to_spice_line,
    };
    use rspice_results::analysis_result::AnalysisResult;
    use rspice_results::run::SimulationRun;
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    use rspice_simulation_contract::config::FrequencySweep;
    use rspice_simulation_contract::sp_config::{SpConfig, SpPortConfig};
    use rspice_simulation_contract::sp_draft::{SpDialogState, SpPortSource};

    let mut bench = Bench::new();
    let r1 = bench.place(ComponentType::Resistor, 0, 0, "R1", "100", "");
    bench.label((r1, 0), "in");
    bench.label((r1, 1), "GND!");
    let netlist = bench.netlist();
    assert!(!netlist.to_ascii_uppercase().contains("GND!"), "{netlist}");

    let mut form = SpDialogState::from_config(&SpConfig {
        start_freq: 1e6,
        stop_freq: 1e6,
        num_points: 1,
        sweep_type: FrequencySweep::Linear,
        ports: vec![SpPortConfig::differential(1, "in", "GND!")],
        ..SpConfig::default()
    });
    form.port_source_idx = Some(SpPortSource::AdHoc.index());
    let draft = AnalysisDraft::SParameter(form);
    let inputs: AnalysisInputs<'_, SimulationRun, AnalysisResult> = AnalysisInputs {
        sim_setup: &Default::default(),
        schematic: &Default::default(),
        selected_components: &Default::default(),
        selection_occurrence: None,
        runs: &[],
        active_run: None,
        project_revision: rspice_vocabulary::product::ObjectRevision::INITIAL,
        plan_payloads: &[],
    };
    let spec = analysis_draft_spec(&inputs, &draft).expect("the form builds a request");
    let card = analysis_spec_to_spice_line(&inputs, &draft, &spec).expect("the form writes a card");

    let result = run_spec_request(
        &EngineBridge::new(),
        spec,
        SpecExecutionOptions::default(),
        &netlist,
        None,
        &ResolvedExecutionDependencies::default(),
        &rspice_core::abort_signal::NoAbort,
    );
    let Ok(crate::results::SimulationResult::Ac { waveforms, .. }) = &result else {
        panic!("{result:?}");
    };
    // S11 = (100 - 50) / (100 + 50).
    let s11 = waveforms["S11"].y_values.read_whole().unwrap()[0];
    assert!((s11 - 1.0 / 3.0).abs() < 1e-9, "S11 = {s11}");
    assert!(card.contains("PORT1=(IN,0,50)"), "{card}");
}

/// An S-parameter form reading the RF ports the sheet places runs on the
/// circuit's own `P` cards. Neither the request nor the `.sp` card it writes
/// names a port, because naming them again would state the ports twice, and
/// the engine refuses that.
#[test]
fn an_sp_form_reading_the_placed_ports_runs_on_the_circuits_own_ports() {
    use crate::analysis_preparation::{
        AnalysisInputs, analysis_draft_spec, analysis_spec_to_spice_line,
    };
    use rspice_results::analysis_result::AnalysisResult;
    use rspice_results::run::SimulationRun;
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    use rspice_simulation_contract::config::FrequencySweep;
    use rspice_simulation_contract::sp_config::SpConfig;
    use rspice_simulation_contract::sp_draft::{SpDialogState, SpPortSource};

    let mut bench = Bench::new();
    let p1 = bench.place(ComponentType::RfPort, 0, 0, "P1", "", "port=1 z0=50");
    let r1 = bench.place(ComponentType::Resistor, 200, 0, "R1", "50", "");
    let p2 = bench.place(ComponentType::RfPort, 400, 0, "P2", "", "port=2 z0=50");
    for (at, net) in [
        ((p1, 0), "p1"),
        ((r1, 0), "p1"),
        ((r1, 1), "p2"),
        ((p2, 0), "p2"),
    ] {
        bench.label(at, net);
    }
    bench.ground((p1, 1));
    bench.ground((p2, 1));
    let netlist = bench.netlist();

    // A form nobody has told reads the ports the sheet places.
    let form = SpDialogState::from_config(&SpConfig {
        start_freq: 1e6,
        stop_freq: 1e6,
        num_points: 1,
        sweep_type: FrequencySweep::Linear,
        ..SpConfig::default()
    });
    assert_eq!(form.port_source(2), SpPortSource::Placed);
    let draft = AnalysisDraft::SParameter(form);
    let inputs: AnalysisInputs<'_, SimulationRun, AnalysisResult> = AnalysisInputs {
        sim_setup: &Default::default(),
        schematic: bench.state.document(),
        selected_components: &Default::default(),
        selection_occurrence: None,
        runs: &[],
        active_run: None,
        project_revision: rspice_vocabulary::product::ObjectRevision::INITIAL,
        plan_payloads: &[],
    };
    let spec = analysis_draft_spec(&inputs, &draft).expect("the form builds a request");
    assert!(
        matches!(&spec, AnalysisSpec::SParameter { ports, .. } if ports.is_empty()),
        "the request names no ports: {spec:?}"
    );
    let card = analysis_spec_to_spice_line(&inputs, &draft, &spec).expect("the form writes a card");
    assert!(!card.to_ascii_uppercase().contains("PORT"), "{card}");

    let result = run_spec_request(
        &EngineBridge::new(),
        spec,
        SpecExecutionOptions::default(),
        &netlist,
        None,
        &ResolvedExecutionDependencies::default(),
        &rspice_core::abort_signal::NoAbort,
    );
    let Ok(crate::results::SimulationResult::Ac { waveforms, .. }) = &result else {
        panic!("{result:?}");
    };
    // A 50 ohm series arm between two 50 ohm ports.
    for (parameter, expected) in [
        ("S11", 1.0 / 3.0),
        ("S12", 2.0 / 3.0),
        ("S21", 2.0 / 3.0),
        ("S22", 1.0 / 3.0),
    ] {
        let measured = waveforms[parameter].y_values.read_whole().unwrap()[0];
        assert!(
            (measured - expected).abs() < 1e-9,
            "{parameter} = {measured}"
        );
    }
}

/// PSP and HBSP bind the ports their producer's deck declares, and a drawn
/// RF Port is declared against node 0 however its labels name the ground.
/// A form whose ports name that ground `GND!` names the same ports, rather
/// than ports the deck does not declare.
#[test]
fn periodic_ports_against_the_drawn_ground_bind_the_drawn_rf_ports() {
    use super::spec::tests::{transferred_hb_dependencies, transferred_pss_dependencies};
    use crate::analysis_preparation::{AnalysisInputs, analysis_draft_spec};
    use rspice_results::analysis_result::AnalysisResult;
    use rspice_results::run::SimulationRun;
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    use rspice_simulation_contract::drafts::FrequencySweepDraft;
    use rspice_simulation_contract::periodic_network_draft::{
        NetworkPortDraft, PeriodicNetworkDraft,
    };

    let mut bench = Bench::new();
    let p1 = bench.place(ComponentType::RfPort, 0, 0, "P1", "", "port=1 z0=50");
    let r1 = bench.place(ComponentType::Resistor, 200, 0, "R1", "50", "");
    let p2 = bench.place(ComponentType::RfPort, 400, 0, "P2", "", "port=2 z0=50");
    for (at, net) in [
        ((p1, 0), "p1"),
        ((r1, 0), "p1"),
        ((r1, 1), "p2"),
        ((p2, 0), "p2"),
        ((p1, 1), "GND!"),
        ((p2, 1), "GND!"),
    ] {
        bench.label(at, net);
    }
    let netlist = bench.netlist();
    assert!(!netlist.to_ascii_uppercase().contains("GND!"), "{netlist}");

    let form = PeriodicNetworkDraft {
        sweep: FrequencySweepDraft {
            start: "10k".to_owned(),
            stop: "10k".to_owned(),
            points: "1".to_owned(),
            sweep: 2,
        },
        ports: ["p1", "p2"]
            .map(|node| NetworkPortDraft {
                node_pos: node.to_owned(),
                node_neg: "GND!".to_owned(),
                z0: "50".to_owned(),
            })
            .to_vec(),
        max_sideband: "1".to_owned(),
        ..PeriodicNetworkDraft::default()
    };
    let inputs: AnalysisInputs<'_, SimulationRun, AnalysisResult> = AnalysisInputs {
        sim_setup: &Default::default(),
        schematic: &Default::default(),
        selected_components: &Default::default(),
        selection_occurrence: None,
        runs: &[],
        active_run: None,
        project_revision: rspice_vocabulary::product::ObjectRevision::INITIAL,
        plan_payloads: &[],
    };
    for (analysis, draft, dependencies) in [
        (
            "PSP",
            AnalysisDraft::Psp(form.clone()),
            transferred_pss_dependencies(&netlist),
        ),
        (
            "HBSP",
            AnalysisDraft::Hbsp(form),
            transferred_hb_dependencies(&netlist),
        ),
    ] {
        let spec = analysis_draft_spec(&inputs, &draft).expect("the form builds a request");
        let result = run_spec_request(
            &EngineBridge::new(),
            spec,
            SpecExecutionOptions::default(),
            &netlist,
            None,
            &dependencies,
            &rspice_core::abort_signal::NoAbort,
        );
        let Ok(crate::results::SimulationResult::Ac { waveforms, .. }) = &result else {
            panic!("{analysis}: {result:?}");
        };
        // A 50 ohm series arm between two 50 ohm ports.
        for (parameter, expected) in [("S11", 1.0 / 3.0), ("S21", 2.0 / 3.0)] {
            let measured = waveforms[parameter].y_values.read_whole().unwrap()[0];
            assert!(
                (measured - expected).abs() < 1e-6,
                "{analysis}: {parameter} = {measured}"
            );
        }
    }
}

/// The transfer-function form swept over a band writes a `.tf` card with the
/// band in the source's place; that card reads back as the same request, and
/// the run draws one curve per independent source, named as the ratio it
/// is, the output over the source, in the output's unit per the source's. Checked against the closed form of the
/// RC divider: from VIN, 1/(1+jwRC); from IX, which drives `out`, R/(1+jwRC).
#[test]
fn a_swept_transfer_function_draws_one_curve_per_source() {
    use crate::analysis_preparation::{
        AnalysisInputs, analysis_draft_spec, analysis_spec_to_spice_line,
    };
    use crate::results::SimulationResult;
    use rspice_results::analysis_result::AnalysisResult;
    use rspice_results::run::SimulationRun;
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    use rspice_simulation_contract::xf_draft::XfDialogState;

    let mut draft = XfDialogState::default();
    draft.ensure_initialized();
    draft.swept = true;
    draft.output_expression = "V(out)".to_owned();
    draft.band.fstart = "10".to_owned();
    draft.band.fstop = "10k".to_owned();
    draft.band.points = "1".to_owned();
    let draft = AnalysisDraft::TransferFunction(draft);
    let inputs: AnalysisInputs<'_, SimulationRun, AnalysisResult> = AnalysisInputs {
        sim_setup: &Default::default(),
        schematic: &Default::default(),
        selected_components: &Default::default(),
        selection_occurrence: None,
        runs: &[],
        active_run: None,
        project_revision: rspice_vocabulary::product::ObjectRevision::INITIAL,
        plan_payloads: &[],
    };
    let spec = analysis_draft_spec(&inputs, &draft).expect("the swept form builds a request");
    let card = analysis_spec_to_spice_line(&inputs, &draft, &spec).expect("the swept card");
    assert_eq!(card, ".tf V(out) dec 1 10 10000");
    let deck = format!(
        "swept xf\nVIN in 0 DC 1\nR1 in out 1k\nC1 out 0 1u\nIX 0 out DC 0\n{card}\n.end\n"
    );
    let queue = crate::manual_deck::build_manual_deck_queue(27.0, &deck)
        .expect("the card reads back from the deck");
    let [read_back] = queue.as_slice() else {
        panic!("one analysis: {}", queue.len());
    };
    // The deck reader upper-cases names; the request is otherwise the same.
    assert_eq!(
        format!("{:?}", read_back.spec).to_ascii_uppercase(),
        format!("{spec:?}").to_ascii_uppercase(),
        "the deck's card is the form's request"
    );

    let result = run_spec_request(
        &EngineBridge::new(),
        spec,
        SpecExecutionOptions::default(),
        &deck,
        None,
        &ResolvedExecutionDependencies::default(),
        &rspice_core::abort_signal::NoAbort,
    )
    .expect("the swept transfer function runs");
    let SimulationResult::Ac {
        frequencies,
        waveforms,
        ..
    } = &result
    else {
        panic!("a swept transfer function is a frequency response: {result:?}");
    };
    assert_eq!(frequencies.len(), 4, "{frequencies:?}");
    for (frequency, decade) in frequencies.iter().zip([10.0, 100.0, 1e3, 1e4]) {
        assert!(
            (frequency - decade).abs() <= 1e-9 * decade,
            "{frequencies:?}"
        );
    }
    let mut names = waveforms.keys().cloned().collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, ["V(out)/IX", "V(out)/VIN"]);
    for (source, unit, scale) in [("V(out)/VIN", "V/V", 1.0), ("V(out)/IX", "V/A", 1e3)] {
        let curve = &waveforms[source];
        assert_eq!(curve.y_unit, unit, "{source}");
        let real = curve.y_values.in_memory().expect("in memory");
        let imag = curve.y_imag.as_ref().expect("complex");
        for (index, frequency) in frequencies.iter().enumerate() {
            let expected = num_complex::Complex64::new(scale, 0.0)
                / num_complex::Complex64::new(1.0, 2.0 * std::f64::consts::PI * frequency * 1e-3);
            let actual = num_complex::Complex64::new(real[index], imag[index]);
            assert!(
                (actual - expected).norm() <= 1e-9 * expected.norm(),
                "{source} at {frequency} Hz: {actual} != {expected}"
            );
        }
    }
    let retained = crate::result_conversion::convert(
        result,
        rspice_results::analysis_type::AnalysisType::Tf,
        "XF",
        || 0.0,
    );
    assert!(retained.success, "{:?}", retained.error_message);
    // Magnitude and phase both carry the ratio, so the two read alike.
    let mut retained_names = retained
        .waveforms
        .iter()
        .map(|waveform| waveform.name.clone())
        .collect::<Vec<_>>();
    retained_names.sort();
    assert_eq!(
        retained_names,
        [
            "phase(V(out)/IX)",
            "phase(V(out)/VIN)",
            "|V(out)/IX|",
            "|V(out)/VIN|"
        ]
    );
    let retained = retained.map_waveforms(|data| rspice_results::waveform::RetainedTrace {
        data,
        color: "#ffffff".to_owned(),
        visible: true,
    });
    assert_eq!(
        rspice_results::result_presentation::opening_sheet(Some(retained.analysis_type), |sheet| {
            rspice_results::renderability::analysis_supports_viewer(sheet, &retained, |_| {})
        },),
        Some(rspice_results::result_presentation::ResultViewer::Bode),
        "a swept transfer function opens on the Bode sheet"
    );
}

/// A swept transfer function reads no input source, and is refused only for
/// what it does read: its output and its band.
#[test]
fn a_swept_transfer_function_refuses_a_band_it_cannot_sweep() {
    use crate::analysis_preparation::{AnalysisInputs, analysis_draft_spec};
    use rspice_results::analysis_result::AnalysisResult;
    use rspice_results::run::SimulationRun;
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    use rspice_simulation_contract::xf_draft::XfDialogState;

    let inputs: AnalysisInputs<'_, SimulationRun, AnalysisResult> = AnalysisInputs {
        sim_setup: &Default::default(),
        schematic: &Default::default(),
        selected_components: &Default::default(),
        selection_occurrence: None,
        runs: &[],
        active_run: None,
        project_revision: rspice_vocabulary::product::ObjectRevision::INITIAL,
        plan_payloads: &[],
    };
    let refusal = |edit: &dyn Fn(&mut XfDialogState)| {
        let mut draft = XfDialogState::default();
        draft.ensure_initialized();
        draft.swept = true;
        draft.output_expression = "V(out)".to_owned();
        edit(&mut draft);
        analysis_draft_spec(&inputs, &AnalysisDraft::TransferFunction(draft))
            .and_then(|spec| spec.validate().map(|()| spec))
            .err()
    };
    assert_eq!(refusal(&|_| {}), None, "no input source is needed");
    let start = refusal(&|draft| draft.band.fstart = "0".to_owned()).expect("zero start");
    assert!(start.contains("start frequency"), "{start}");
    let stop = refusal(&|draft| draft.band.fstop = "0.5".to_owned()).expect("stop below start");
    assert!(stop.contains("stop frequency"), "{stop}");
    let output = refusal(&|draft| draft.output_expression = "out".to_owned()).expect("bare node");
    assert!(output.contains("V(node)"), "{output}");
}

/// The stability form with a differential probe chosen asks for both halves
/// and the loop, writes them on its card, and the card reads back as the same
/// request.
#[test]
fn a_differential_probe_request_reads_back_from_its_card() {
    use crate::analysis_preparation::{
        AnalysisInputs, analysis_draft_spec, analysis_spec_to_spice_line,
    };
    use rspice_results::analysis_result::AnalysisResult;
    use rspice_results::run::SimulationRun;
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    use rspice_simulation_contract::analysis_spec::AnalysisSpec;
    use rspice_simulation_contract::stb_draft::{StbDialogState, StbLoop, StbProbePair};

    let mut draft = StbDialogState::default();
    draft.ensure_initialized();
    draft.probe_source = "VDLOOP1".to_owned();
    draft.pair = Some(StbLoop::Differential);
    let draft = AnalysisDraft::Stb(draft);
    let inputs: AnalysisInputs<'_, SimulationRun, AnalysisResult> = AnalysisInputs {
        sim_setup: &Default::default(),
        schematic: &Default::default(),
        selected_components: &Default::default(),
        selection_occurrence: None,
        runs: &[],
        active_run: None,
        project_revision: rspice_vocabulary::product::ObjectRevision::INITIAL,
        plan_payloads: &[],
    };
    let spec = analysis_draft_spec(&inputs, &draft).expect("the form builds a request");
    let AnalysisSpec::Stb {
        probe_node,
        probe_pair,
        ..
    } = &spec
    else {
        panic!("a stability request: {spec:?}");
    };
    assert_eq!(probe_node, "VDLOOP1_P");
    assert_eq!(
        probe_pair,
        &Some(StbProbePair {
            second: "VDLOOP1_N".to_owned(),
            loop_mode: StbLoop::Differential,
        })
    );
    let card = analysis_spec_to_spice_line(&inputs, &draft, &spec).expect("the card");
    assert!(
        card.contains("probe=VDLOOP1_P probe2=VDLOOP1_N loop=dm"),
        "{card}"
    );
    let deck = format!(
        "pair\nVDLOOP1_P a b 0\nVDLOOP1_N c d 0\nR1 b c 1k\nR2 d a 1k\nR3 a 0 1k\n{card}\n.end\n"
    );
    let queue = crate::manual_deck::build_manual_deck_queue(27.0, &deck)
        .expect("the card reads back from the deck");
    let [read_back] = queue.as_slice() else {
        panic!("one analysis: {}", queue.len());
    };
    assert_eq!(
        format!("{:?}", read_back.spec).to_ascii_uppercase(),
        format!("{spec:?}").to_ascii_uppercase(),
        "the deck's card is the form's request"
    );
}

/// The DC form sweeping a model parameter writes `.dc NM:VTO …`, and the run
/// moves both transistors bound to the model, as QSPICE does with the card
/// reading `VTO={vt}` (the engine test of the same circuit holds the decks).
#[test]
fn a_model_parameter_sweep_moves_every_part_bound_to_the_model() {
    use crate::analysis_preparation::{
        AnalysisInputs, analysis_draft_spec, analysis_spec_to_spice_line,
    };
    use crate::results::SimulationResult;
    use rspice_results::analysis_result::AnalysisResult;
    use rspice_results::run::SimulationRun;
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;

    let draft = AnalysisDraft::DcSweep(rspice_simulation_contract::drafts::DcSetup {
        source: "NM:VTO".to_owned(),
        start: "0.5".to_owned(),
        stop: "1.1".to_owned(),
        step: "0.2".to_owned(),
        ..Default::default()
    });
    let inputs: AnalysisInputs<'_, SimulationRun, AnalysisResult> = AnalysisInputs {
        sim_setup: &Default::default(),
        schematic: &Default::default(),
        selected_components: &Default::default(),
        selection_occurrence: None,
        runs: &[],
        active_run: None,
        project_revision: rspice_vocabulary::product::ObjectRevision::INITIAL,
        plan_payloads: &[],
    };
    let spec = analysis_draft_spec(&inputs, &draft).expect("the form builds a request");
    let card = analysis_spec_to_spice_line(&inputs, &draft, &spec).expect("the card");
    assert!(
        card.to_ascii_uppercase().starts_with(".DC NM:VTO"),
        "{card}"
    );
    let deck = format!(
        "model sweep\nVDD vdd 0 3\nVG g 0 1.5\nRD1 vdd d1 10k\nM1 d1 g 0 0 NM W=10u L=1u\n\
         RD2 vdd d2 20k\nM2 d2 g 0 0 NM W=20u L=1u\n\
         .model NM NMOS(LEVEL=1 VTO=0.7 KP=100u LAMBDA=0.02)\n{card}\n.end\n"
    );
    let result = run_spec_request(
        &EngineBridge::new(),
        spec,
        SpecExecutionOptions::default(),
        &deck,
        None,
        &ResolvedExecutionDependencies::default(),
        &rspice_core::abort_signal::NoAbort,
    )
    .expect("the model parameter sweeps");
    let SimulationResult::DcSweep { waveforms, .. } = &result else {
        panic!("a DC sweep: {result:?}");
    };
    let read = |name: &str| {
        let (_, curve) = waveforms
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("no {name} in {:?}", waveforms.keys()));
        curve.y_values.in_memory().expect("in memory").to_vec()
    };
    // QSPICE at VTO = 0.5 and 1.1 V.
    for (name, first, last) in [
        ("V(d1)", 0.3168149108900646, 2.165354287854178),
        ("V(d2)", 0.07587065180997163, 0.2480697851201787),
    ] {
        let curve = read(name);
        assert_eq!(curve.len(), 4, "{name}");
        assert!(
            (curve[0] - first).abs() <= 1e-6 * first,
            "{name}: {}",
            curve[0]
        );
        assert!(
            (curve[3] - last).abs() <= 1e-6 * last,
            "{name}: {}",
            curve[3]
        );
    }
}
