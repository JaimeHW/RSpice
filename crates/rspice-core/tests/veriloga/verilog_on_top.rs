//! Verilog-AMS on top: a design that instantiates SPICE cells as leaves of its
//! own hierarchy, and a discipline boundary inside the design.
//!
//! Each case has a closed-form answer. A leaf is built as a card of the deck,
//! so the leaves' arithmetic is the deck's. A discrete port inside the design
//! that lands on a circuit node converts as a deck-level port does: a
//! converter where the node is analog, no converter where only XSPICE digital
//! inputs read it, and a split where both read it.

use rspice_core::circuit::{ConverterKind, ConverterSource};
use rspice_core::engine::TransientResult;
use rspice_core::xspice::DigitalState;
use rspice_core::{Engine, Netlist};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct SourceFile(std::path::PathBuf);

impl SourceFile {
    fn new(source: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "rspice_verilog_on_top_{}_{}.vams",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, source).expect("write source file");
        Self(path)
    }

    fn path(&self) -> String {
        self.0.display().to_string().replace('\\', "/")
    }
}

impl Drop for SourceFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("deck parses: {error}\n{deck}"))
}

fn operating_point(deck: &Netlist, node: &str) -> f64 {
    let result = Engine::default()
        .run_dc_op(deck)
        .unwrap_or_else(|error| panic!("the operating point solves: {error}"));
    result
        .try_voltage_named(node)
        .unwrap_or_else(|| panic!("node {node} missing from {:?}", result.node_names))
}

/// A `reg` held at 1, driving a net of the design that an electrical port of
/// the design also connects. The drive reaches the deck only through the
/// discipline boundary inside the design.
const HELD_ONE: &str = "`include \"disciplines.vams\"\n\
                        `timescale 1ns/1ps\n\
                        module drv(o);\n\
                        \x20 output o;\n\
                        \x20 reg o;\n\
                        \x20 initial o = 1'b1;\n\
                        endmodule\n\
                        module t(n);\n\
                        \x20 inout n;\n\
                        \x20 electrical n;\n\
                        \x20 drv u(n);\n\
                        endmodule\n";

/// The shipped `d2a` signature, selected by a rule set of the design's own.
const D2A_RULES: &str = "connectmodule d2a(d, a);\n\
                         \x20   input d;\n\
                         \x20   output a;\n\
                         \x20   logic d;\n\
                         \x20   electrical a;\n\
                         \x20   parameter real vsup = 3.3;\n\
                         \x20   parameter real vsupmin = 0;\n\
                         \x20   parameter real vlo = 0;\n\
                         \x20   parameter real vhi = vsup;\n\
                         \x20   parameter real vx = (vlo + vhi) / 2;\n\
                         \x20   parameter real vz = vx;\n\
                         \x20   parameter real rlo = 20;\n\
                         \x20   parameter real rhi = 20;\n\
                         \x20   parameter real rx = min(rlo, rhi);\n\
                         \x20   parameter real rz = inf;\n\
                         \x20   parameter real rsup = min(rlo, rhi) / 10;\n\
                         \x20   parameter real rpull = 10e3;\n\
                         \x20   parameter real rweak = 100e3;\n\
                         \x20   parameter real trise = 0;\n\
                         \x20   parameter real tfall = 0;\n\
                         \x20   parameter real tdelay = 0;\n\
                         endmodule\n\
                         connectrules r;\n\
                         \x20 connect d2a;\n\
                         endconnectrules\n";

/// A discrete output inside the design on a net an electrical port of the
/// design carries out to the deck is converted by the deck's D/A: a 1 at
/// `.param vcc` = 3.3 V behind the D/A's 20 ohm, into 1k, is
/// 3.3 * 1000 / 1020 = 3.235294 V. A rule set naming the shipped `d2a`
/// signature selects the same converter at circuit level, so it gives the
/// same answer rather than an internal error.
#[test]
fn a_discipline_boundary_inside_the_design_is_converted_at_the_deck() {
    let expected = 3.3 * 1000.0 / 1020.0;
    for (label, source, options) in [
        ("no rules", HELD_ONE.to_string(), ""),
        (
            "shipped d2a rule",
            format!("{HELD_ONE}{D2A_RULES}"),
            ".options connectrules=r\n",
        ),
    ] {
        let source = SourceFile::new(&source);
        let deck = parse(&format!(
            "* {label}\n\
             .hdl \"{}\" module=t\n\
             {options}\
             .param vcc=3.3\n\
             xt out t\n\
             rload out 0 1k\n\
             .op\n\
             .end\n",
            source.path()
        ));
        let out = operating_point(&deck, "out");
        println!("ATTRIBUTE {label}: v(out)={out:.9} expected={expected:.9}");
        assert!(
            (out - expected).abs() < 1.0e-6,
            "{label}: v(out) is 3.3 * 1000 / 1020 = {expected}, got {out}"
        );
    }
}

/// Two 1k leaves in series across a 1 V port, the other end on the design's
/// ground: the midpoint, a net of the design only the leaves touch, sits at
/// 1 * 1k / (1k + 1k) = 0.5 V. The same holds when one leaf is a deck
/// `.subckt` instead of the Annex E `resistor`.
#[test]
fn spice_leaves_inside_the_design_divide_a_port() {
    for (label, upper) in [
        ("two resistors", "resistor #(.r(1e3)) r1(p, m);"),
        ("a subckt and a resistor", "half r1(p, m);"),
    ] {
        let source = SourceFile::new(&format!(
            "`include \"disciplines.vams\"\n\
             module top(p);\n\
             \x20 inout p;\n\
             \x20 electrical p, m;\n\
             \x20 electrical gnd;\n\
             \x20 ground gnd;\n\
             \x20 {upper}\n\
             \x20 resistor #(.r(1e3)) r2(m, gnd);\n\
             endmodule\n"
        ));
        let deck = parse(&format!(
            "* {label}\n\
             .subckt half a b\n\
             r1 a b 1k\n\
             .ends\n\
             .hdl \"{}\" module=top\n\
             vin in 0 1\n\
             xtop in top\n\
             .op\n\
             .end\n",
            source.path()
        ));
        let mid = operating_point(&deck, "xtop.m");
        println!("ATTRIBUTE {label}: v(xtop.m)={mid:.12}");
        assert!(
            (mid - 0.5).abs() < 1.0e-9,
            "{label}: v(xtop.m) is 1 * 1k / 2k = 0.5, got {mid}"
        );
    }
}

/// A portless design whose `reg` drives a deck subcircuit whose port reaches
/// only an XSPICE `d_buffer` input. The net is digital on both sides, so the
/// build inserts no converter, and the buffer's output repeats every value
/// of the `reg` one buffer delay later.
#[test]
fn a_reg_on_a_digital_only_leaf_port_shares_its_event_net() {
    let source = SourceFile::new(
        "`timescale 1ns/1ps\n\
         module top;\n\
         \x20 reg q;\n\
         \x20 initial begin\n\
         \x20   q = 1'b0;\n\
         \x20   #10 q = 1'b1;\n\
         \x20   #10 q = 1'b0;\n\
         \x20   #10 q = 1'b1;\n\
         \x20 end\n\
         \x20 abuf u1(q);\n\
         endmodule\n",
    );
    let deck = parse(&format!(
        "* d_buffer leaf\n\
         .subckt abuf a\n\
         a1 a y buf\n\
         .ends\n\
         .model buf d_buffer(rise_delay=1n fall_delay=1n)\n\
         .hdl \"{}\" module=top\n\
         xtop top\n\
         .tran 0.1n 40n\n\
         .end\n",
        source.path()
    ));
    let circuit = Engine::default()
        .build_circuit(&deck)
        .unwrap_or_else(|error| panic!("the deck builds: {error}"));
    assert!(
        circuit.converter_insertions().is_empty(),
        "a digital-only net needs no converter: {:?}",
        circuit.converter_insertions()
    );

    let result = Engine::default()
        .run_tran(&deck, 40.0e-9, 0.1e-9)
        .unwrap_or_else(|error| panic!("transient solves: {error}"));
    let reg = edges(&result, "xtop.q");
    let buffered = edges(&result, "xtop.u1.y");
    println!("ATTRIBUTE reg={reg:?} buffered={buffered:?}");
    let expected = [
        (10.0e-9, DigitalState::One),
        (20.0e-9, DigitalState::Zero),
        (30.0e-9, DigitalState::One),
    ];
    for (trace, delay) in [(&reg, 0.0), (&buffered, 1.0e-9)] {
        assert_eq!(trace.len(), expected.len(), "{trace:?}");
        for ((time, state), (at, value)) in trace.iter().zip(expected) {
            assert_eq!(*state, value, "{trace:?}");
            assert!(
                (time - (at + delay)).abs() < 1.0e-15,
                "an edge at {at:e} lands at {:e}, got {time:e}: {trace:?}",
                at + delay
            );
        }
    }
}

/// A leaf port that reaches an XSPICE digital input and a resistor splits its
/// net as Verilog-AMS auto-insertion does: the buffer stays on the digital
/// segment and reads the `reg` itself, and one D/A in front of the resistor
/// serves the analog side. So the buffer repeats each edge exactly one buffer
/// delay later, with no converter ramp or threshold between, while the node
/// holds `.param vcc` = 3.3 V behind the D/A's 20 ohm into 1k,
/// 3.3 * 1000 / 1020 = 3.235294 V, and 0 V while `q` is low.
#[test]
fn a_leaf_port_reaching_digital_and_analog_elements_splits_its_net() {
    let source = SourceFile::new(
        "`timescale 1ns/1ps\n\
         module top;\n\
         \x20 reg q;\n\
         \x20 initial begin\n\
         \x20   q = 1'b0;\n\
         \x20   #10 q = 1'b1;\n\
         \x20   #10 q = 1'b0;\n\
         \x20   #10 q = 1'b1;\n\
         \x20 end\n\
         \x20 mixed u1(q);\n\
         endmodule\n",
    );
    let deck = parse(&format!(
        "* mixed leaf port\n\
         .subckt mixed a\n\
         a1 a y buf\n\
         rl a 0 1k\n\
         .ends\n\
         .model buf d_buffer(rise_delay=1n fall_delay=1n)\n\
         .hdl \"{}\" module=top\n\
         .param vcc=3.3\n\
         xtop top\n\
         .tran 0.1n 40n\n\
         .end\n",
        source.path()
    ));
    let circuit = Engine::default()
        .build_circuit(&deck)
        .unwrap_or_else(|error| panic!("a port reaching both domains splits its net: {error}"));
    let insertions = circuit.converter_insertions();
    println!("ATTRIBUTE insertions={insertions:?}");
    assert_eq!(
        insertions.len(),
        1,
        "one converter serves the net: {insertions:?}"
    );
    let record = &insertions[0];
    assert_eq!(record.boundary, "xtop.q", "{record:?}");
    assert_eq!(record.kind, ConverterKind::D2a, "{record:?}");
    let supply = record.supply.as_ref().expect("a D/A has a supply");
    assert_eq!(supply.level, 3.3, "{record:?}");
    assert_eq!(
        supply.source,
        ConverterSource::Parameter("vcc".into()),
        "{record:?}"
    );

    let result = Engine::default()
        .run_tran(&deck, 40.0e-9, 0.1e-9)
        .unwrap_or_else(|error| panic!("transient solves: {error}"));
    let reg = edges(&result, "xtop.q");
    let buffered = edges(&result, "xtop.u1.y");
    println!("ATTRIBUTE reg={reg:?} buffered={buffered:?}");
    let expected = [
        (10.0e-9, DigitalState::One),
        (20.0e-9, DigitalState::Zero),
        (30.0e-9, DigitalState::One),
    ];
    for (trace, delay) in [(&reg, 0.0), (&buffered, 1.0e-9)] {
        assert_eq!(trace.len(), expected.len(), "{trace:?}");
        for ((time, state), (at, value)) in trace.iter().zip(expected) {
            assert_eq!(*state, value, "{trace:?}");
            assert!(
                (time - (at + delay)).abs() < 1.0e-15,
                "the buffer reads the reg on the segment: an edge at {at:e} lands at {:e}, \
                 got {time:e}: {trace:?}",
                at + delay
            );
        }
    }

    let node = result
        .try_voltage_waveform_named("xtop.q")
        .expect("the split net keeps its electrical node");
    let held = |at: f64| {
        let index = result.time.iter().rposition(|time| *time <= at).unwrap();
        node[index]
    };
    let high = 3.3 * 1000.0 / 1020.0;
    for (at, level) in [
        (5.0e-9, 0.0),
        (18.0e-9, high),
        (28.0e-9, 0.0),
        (38.0e-9, high),
    ] {
        let value = held(at);
        println!("ATTRIBUTE v(xtop.q)@{at:e}={value:.9}");
        assert!(
            (value - level).abs() < 1.0e-6,
            "v(xtop.q) at {at:e} is {level}, got {value}"
        );
    }
}

/// The one split a net cannot take: its module port is four-state and the
/// code model on it reads real values, so the net holds no one value a
/// converter could carry. The build refuses it, naming the instance, the
/// port, the node and why.
#[test]
fn a_leaf_port_meeting_unlike_event_domains_and_an_analog_element_is_refused() {
    let source = SourceFile::new(
        "`timescale 1ns/1ps\n\
         module top;\n\
         \x20 reg q;\n\
         \x20 initial q = 1'b1;\n\
         \x20 mixed u1(q);\n\
         endmodule\n",
    );
    let deck = parse(&format!(
        "* unlike domains on a leaf port\n\
         .subckt mixed a\n\
         a1 a y gain\n\
         rl a 0 1k\n\
         .ends\n\
         .model gain real_gain\n\
         .hdl \"{}\" module=top\n\
         xtop top\n\
         .tran 0.1n 10n\n\
         .end\n",
        source.path()
    ));
    let message = match Engine::default().build_circuit(&deck) {
        Ok(circuit) => panic!(
            "four-state and real-valued ports on one split net are refused: {:?}",
            circuit.converter_insertions()
        ),
        Err(error) => error.to_string(),
    };
    println!("ATTRIBUTE refusal={message}");
    for fragment in ["'xtop'", "'q'", "'xtop.q'", "unlike event domains"] {
        assert!(
            message.to_ascii_lowercase().contains(fragment),
            "the refusal names {fragment}: {message}"
        );
    }
}

/// The corpus LDO testbench with Verilog-AMS on top: the trim register's four
/// `reg` outputs drive the `ldo` subcircuit's switch controls through
/// electrical nets of `top`. Each is a discipline boundary inside the design,
/// so the report lists one D/A per trim bit on `xtop.tr<k>`, supplied by the
/// deck's `.param vcc` = 1.8 V.
#[test]
fn the_corpus_trim_register_converts_at_the_deck_supply() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/mixed-corpus/c12-ldo-tb/deck/top.op.cir");
    let deck = Netlist::parse_file(&path)
        .unwrap_or_else(|error| panic!("{} parses: {error}", path.display()));
    let circuit = Engine::default()
        .build_circuit(&deck)
        .unwrap_or_else(|error| panic!("the deck builds: {error}"));
    let mut trims: Vec<_> = circuit
        .converter_insertions()
        .iter()
        .filter(|record| record.boundary.starts_with("xtop.tr"))
        .collect();
    trims.sort_by(|a, b| a.boundary.cmp(&b.boundary));
    let boundaries: Vec<&str> = trims
        .iter()
        .map(|record| record.boundary.as_str())
        .collect();
    assert_eq!(
        boundaries,
        ["xtop.tr0", "xtop.tr1", "xtop.tr2", "xtop.tr3"],
        "{:?}",
        circuit.converter_insertions()
    );
    for record in trims {
        println!("ATTRIBUTE {record:?}");
        assert_eq!(record.kind, ConverterKind::D2a, "{record:?}");
        let supply = record.supply.as_ref().expect("a D/A has a supply");
        assert_eq!(supply.level, 1.8, "{record:?}");
        assert_eq!(
            supply.source,
            ConverterSource::Parameter("vcc".into()),
            "{record:?}"
        );
    }
}

/// The value changes of `node`'s event trace after time zero.
fn edges(result: &TransientResult, node: &str) -> Vec<(f64, DigitalState)> {
    let trace = result
        .digital_traces
        .iter()
        .find(|trace| trace.node_name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| {
            panic!(
                "no trace for {node}: {:?}",
                result
                    .digital_traces
                    .iter()
                    .map(|trace| &trace.node_name)
                    .collect::<Vec<_>>()
            )
        });
    let mut edges: Vec<(f64, DigitalState)> = Vec::new();
    let mut last = None;
    for point in &trace.points {
        let state = point.value.state;
        if last.is_some_and(|last| last != state) && point.time > 0.0 {
            edges.push((point.time, state));
        }
        last = Some(state);
    }
    edges
}

/// A `reg` of the design driving a child whose input is `electrical`: the
/// child buffers the node its input is on onto the design's port.
const REG_INTO_ANALOG: &str = "`include \"disciplines.vams\"\n\
                               `timescale 1ns/1ps\n\
                               module buf_a(a, y);\n\
                               \x20 input a; output y;\n\
                               \x20 electrical a, y;\n\
                               \x20 analog V(y) <+ V(a);\n\
                               endmodule\n\
                               module t(out);\n\
                               \x20 output out;\n\
                               \x20 electrical out;\n\
                               \x20 reg d;\n\
                               \x20 initial begin d = 1'b0; #20 d = 1'b1; #20 d = 1'b0; end\n\
                               \x20 buf_a u(d, out);\n\
                               endmodule\n";

/// The shipped `d2a` signature, selected with levels and edges of the
/// design's own.
fn d2a_rules(statement: &str) -> String {
    D2A_RULES.replace("  connect d2a;", &format!("  connect d2a {statement};"))
}

fn reg_into_analog_deck(source: &SourceFile, options: &str) -> Netlist {
    parse(&format!(
        "* reg into an electrical input\n\
         .hdl \"{}\" module=t\n\
         {options}\
         .param vcc=1.8\n\
         xt out t\n\
         rload out 0 1meg\n\
         .tran 0.1n 60n\n\
         .end\n",
        source.path()
    ))
}

/// The voltage of `node` at `time`, interpolated between the time points
/// either side of it.
fn voltage_at(result: &TransientResult, node: &str, time: f64) -> f64 {
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} missing from {:?}", result.node_names));
    let after = result
        .time
        .iter()
        .position(|at| *at >= time)
        .unwrap_or_else(|| panic!("the run ends before {time}"));
    let voltages = &result.voltages[index];
    if after == 0 {
        return voltages[0];
    }
    let (t0, t1) = (result.time[after - 1], result.time[after]);
    let (v0, v1) = (voltages[after - 1], voltages[after]);
    v0 + (v1 - v0) * (time - t0) / (t1 - t0)
}

/// A `reg` inside the design meets a child's `electrical` input, and section
/// 7.8 puts a connect module where they meet, as it does at the deck: the
/// analog side sees the `reg`'s edges at the levels and the edge time the
/// design's connect rule states, 0 to 1.8 V in 2 ns. This was refused, "this
/// compiler inserts connect modules only where a deck node joins discrete and
/// analog ports, not inside a design".
#[test]
fn a_reg_driving_a_childs_electrical_input_converts_inside_the_design() {
    let source = SourceFile::new(&format!(
        "{REG_INTO_ANALOG}{}",
        d2a_rules("#(.vsup(1.8), .trise(2n), .tfall(2n))")
    ));
    let deck = reg_into_analog_deck(&source, ".options connectrules=r\n");
    let result = Engine::default()
        .run_tran(&deck, 60.0e-9, 0.1e-9)
        .unwrap_or_else(|error| panic!("the transient solves: {error}"));
    // The `reg` rises at 20 ns and falls at 40 ns; each edge is a 2 ns ramp
    // between the rule's 0 and 1.8 V.
    for (time, expected) in [
        (10.0e-9, 0.0),
        (20.0e-9, 0.0),
        (20.5e-9, 0.45),
        (21.0e-9, 0.9),
        (22.0e-9, 1.8),
        (30.0e-9, 1.8),
        (40.0e-9, 1.8),
        (41.0e-9, 0.9),
        (42.0e-9, 0.0),
        (50.0e-9, 0.0),
    ] {
        let out = voltage_at(&result, "out", time);
        println!("ATTRIBUTE v(out) at {:.1} ns = {out:.6} V", time * 1e9);
        assert!(
            (out - expected).abs() < 2.0e-2,
            "v(out) at {time} s is {expected} V, got {out}"
        );
    }

    let circuit = Engine::default()
        .build_circuit(&deck)
        .unwrap_or_else(|error| panic!("the deck builds: {error}"));
    let report = circuit.converter_report();
    println!(
        "ATTRIBUTE {}",
        rspice_core::circuit::converter_report_text(&report)
    );
    let [group] = report.as_slice() else {
        panic!("{report:?}")
    };
    assert_eq!(
        group.headline(),
        "1 digital-to-analog converter, d2a (connect rule in r: 0 to 1.8 V, 2 ns rise, 2 ns fall)"
    );
    assert_eq!(group.default_warning(), None);
    let [cause] = group.causes.as_slice() else {
        panic!("{:?}", group.causes)
    };
    assert_eq!(
        (cause.port.as_str(), cause.instances.as_slice()),
        ("d", &["xt".to_owned()][..])
    );
}

/// With no connect rule of the design's own, the built-in rule set chooses
/// the converter, and the run says so: the report names the boundary, its
/// count and the rule, and a warning names the default and how to state
/// levels instead.
#[test]
fn a_boundary_only_the_built_in_rule_set_converts_is_reported_with_a_warning() {
    let source = SourceFile::new(REG_INTO_ANALOG);
    let deck = reg_into_analog_deck(&source, "");
    let circuit = Engine::default()
        .build_circuit(&deck)
        .unwrap_or_else(|error| panic!("the deck builds: {error}"));
    let report = circuit.converter_report();
    let text = rspice_core::circuit::converter_report_text(&report);
    println!("ATTRIBUTE {text}");
    let [group] = report.as_slice() else {
        panic!("{report:?}")
    };
    assert_eq!(group.count(), 1);
    assert!(group.built_in_default, "{group:?}");
    assert!(
        text.contains(
            "1 digital-to-analog converter, d2a (built-in default, rule set rspice_builtin"
        ) && text.contains("d at xt"),
        "{text}"
    );
    let warning = group
        .default_warning()
        .expect("the default is warned about");
    println!("ATTRIBUTE {warning}");
    assert!(
        warning.contains("the built-in default `d2a`") && warning.contains(".connectrules"),
        "{warning}"
    );
}

/// A child's discrete output on a net the design's analog block probes is
/// converted where they meet, and the block sees the output at the deck's
/// supply: 2 * 1.8 = 3.6 V.
#[test]
fn a_childs_discrete_output_drives_its_parents_analog_block() {
    let source = SourceFile::new(
        "`include \"disciplines.vams\"\n\
         module drv(o);\n\
         \x20 output o; reg o;\n\
         \x20 initial o = 1'b1;\n\
         endmodule\n\
         module t(out);\n\
         \x20 output out;\n\
         \x20 electrical out, m;\n\
         \x20 drv u(m);\n\
         \x20 analog V(out) <+ 2.0 * V(m);\n\
         endmodule\n",
    );
    let deck = parse(&format!(
        "* discrete output into an analog block\n\
         .hdl \"{}\" module=t\n\
         .param vcc=1.8\n\
         xt out t\n\
         rload out 0 1k\n\
         .op\n\
         .end\n",
        source.path()
    ));
    let out = operating_point(&deck, "out");
    println!("ATTRIBUTE v(out)={out:.9}");
    assert!((out - 3.6).abs() < 1.0e-6, "v(out) is 2 * 1.8 V, got {out}");
}

/// A wire of the design on a child's `inout` `electrical` port is converted
/// both ways where they meet. The `reg` behind the wire drives a 1 through
/// the converter's 20 ohm into the child's 1k: 1.8 * 1000 / 1020 V.
#[test]
fn a_wire_on_a_childs_inout_electrical_port_converts_both_ways() {
    let source = SourceFile::new(
        "`include \"disciplines.vams\"\n\
         module load(a, y);\n\
         \x20 inout a; output y;\n\
         \x20 electrical a, y;\n\
         \x20 analog begin I(a) <+ V(a) / 1k; V(y) <+ V(a); end\n\
         endmodule\n\
         module t(out);\n\
         \x20 output out;\n\
         \x20 electrical out;\n\
         \x20 reg d; wire w;\n\
         \x20 initial d = 1'b1;\n\
         \x20 assign w = d;\n\
         \x20 load u(w, out);\n\
         endmodule\n",
    );
    let deck = parse(&format!(
        "* wire on an inout electrical port\n\
         .hdl \"{}\" module=t\n\
         .param vcc=1.8\n\
         xt out t\n\
         rload out 0 1meg\n\
         .op\n\
         .end\n",
        source.path()
    ));
    let out = operating_point(&deck, "out");
    let expected = 1.8 * 1000.0 / 1020.0;
    println!("ATTRIBUTE v(out)={out:.9} expected={expected:.9}");
    assert!(
        (out - expected).abs() < 1.0e-3,
        "v(out) is 1.8 * 1000 / 1020 = {expected}, got {out}"
    );
}

/// Two domains of one design, each `reg` held at 1 behind a port whose
/// `supplySensitivity` attribute names the supply port of its own module:
/// one wired to a 1.8 V rail, the other to a 3.3 V rail.
const TWO_DOMAINS: &str = "`include \"disciplines.vams\"\n\
                           module hold(vdd, q);\n\
                           \x20 inout vdd; electrical vdd;\n\
                           \x20 (* supplySensitivity = \"vdd\" *) output q;\n\
                           \x20 reg q;\n\
                           \x20 initial q = 1'b1;\n\
                           endmodule\n\
                           module t(out18, out33, vdd18, vdd33);\n\
                           \x20 output out18, out33; inout vdd18, vdd33;\n\
                           \x20 electrical out18, out33, vdd18, vdd33, m18, m33;\n\
                           \x20 hold h18(vdd18, m18);\n\
                           \x20 hold h33(vdd33, m33);\n\
                           \x20 analog begin\n\
                           \x20   V(out18) <+ V(m18);\n\
                           \x20   V(out33) <+ V(m33);\n\
                           \x20 end\n\
                           endmodule\n";

/// A connect module whose levels follow its supply port: Cadence's
/// supply-sensitive form.
const D2A_SUPPLIED: &str = "connectmodule d2a_sup(d, a, vsup);\n\
                            \x20   input d; logic d;\n\
                            \x20   output a; electrical a;\n\
                            \x20   inout vsup; electrical vsup;\n\
                            \x20   analog I(a) <+ (V(a) - (d ? V(vsup) : 0.0)) / 20.0;\n\
                            endmodule\n\
                            connectrules sup;\n\
                            \x20 connect d2a_sup;\n\
                            endconnectrules\n";

/// A 1.8 V and a 3.3 V domain in one design each convert at their own
/// supply, the one the port's `supplySensitivity` attribute names in its
/// module, and not at the deck's 5 V: the analog block reads each held 1
/// at its rail. This holds for the built-in converter, which binds its
/// supply live to the net, and for a connect module with a supply port,
/// which was refused inside a design ("this compiler binds a supply port
/// only where a deck node joins discrete and analog ports"). The report
/// names the supply each group converts at.
#[test]
fn each_supply_domain_inside_a_design_converts_at_its_own_supply() {
    for (label, rules, options) in [
        ("built-in converter", "", ""),
        (
            "connect module with a supply port",
            D2A_SUPPLIED,
            ".options connectrules=sup\n",
        ),
    ] {
        let source = SourceFile::new(&format!("{TWO_DOMAINS}{rules}"));
        let deck = parse(&format!(
            "* {label}\n\
             .hdl \"{}\" module=t\n\
             {options}\
             .param vcc=5\n\
             xt out18 out33 v18 v33 t\n\
             v18 v18 0 1.8\n\
             v33 v33 0 3.3\n\
             rl18 out18 0 1meg\n\
             rl33 out33 0 1meg\n\
             .op\n\
             .end\n",
            source.path()
        ));
        for (node, expected) in [("out18", 1.8), ("out33", 3.3)] {
            let out = operating_point(&deck, node);
            println!("ATTRIBUTE {label}: v({node})={out:.9} expected={expected}");
            assert!(
                (out - expected).abs() < 1.0e-6,
                "{label}: v({node}) is {expected} V, got {out}"
            );
        }
        let circuit = Engine::default()
            .build_circuit(&deck)
            .unwrap_or_else(|error| panic!("{label}: the deck builds: {error}"));
        let report = circuit.converter_report();
        let text = rspice_core::circuit::converter_report_text(&report);
        println!("ATTRIBUTE {label}: {text}");
        let headlines: Vec<String> = report.iter().map(|group| group.headline()).collect();
        assert_eq!(headlines.len(), 2, "{label}: one group per supply: {text}");
        for supply in ["live supply v18", "live supply v33"] {
            assert!(
                headlines
                    .iter()
                    .any(|headline| headline.to_ascii_lowercase().contains(supply)),
                "{label}: a group names {supply}: {text}"
            );
        }
    }
}
