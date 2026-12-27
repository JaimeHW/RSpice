//! Parallel-multiplicity (`m=`) semantics across devices and hierarchy.
//!
//! The defining property of `m` is exact parallel equivalence: an instance
//! with `m=N` must produce the same solution as N explicit copies wired in
//! parallel. Every test below checks that property (or composition of the
//! factor through subcircuit hierarchy) at the operating point.

use super::op_point;

use op_point::op_voltage;
use rspice_core::config::{ExpressionDialect, SpiceDialect};
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::{ElementKind, Netlist, NetlistParseOptions, flatten_netlist};

fn xyce_netlist(deck: &str) -> Netlist {
    Netlist::parse_with_options(
        deck,
        NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..NetlistParseOptions::default()
        },
    )
    .expect("Xyce deck parses")
}

fn xyce_op_voltage(deck: &str, node: &str) -> f64 {
    let netlist = xyce_netlist(deck);
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
    let op = engine.run_dc_op(&netlist).expect("operating point solves");
    let idx = op
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} missing from OP result"));
    op.node_voltages[idx]
}

fn xyce_ac_magnitude(deck: &str, node: &str, frequency: f64) -> f64 {
    let netlist = xyce_netlist(deck);
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
    let result = engine
        .run_ac(&netlist, &[frequency])
        .expect("AC analysis solves");
    let idx = result[0]
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} missing from AC result"));
    result[0].voltages[idx].norm()
}

fn resistor_conductance(deck: &str, name: &str) -> f64 {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let circuit = Engine::default()
        .build_circuit(&netlist)
        .expect("circuit builds");
    let resistors = circuit.resistor_storage();
    let idx = resistors
        .names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("resistor {name} missing; have {:?}", resistors.names));
    resistors.conductances[idx]
}

fn capacitance_of(deck: &str, name: &str) -> f64 {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let circuit = Engine::default()
        .build_circuit(&netlist)
        .expect("circuit builds");
    let capacitors = circuit.capacitor_storage();
    let idx = capacitors
        .names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("capacitor {name} missing; have {:?}", capacitors.names));
    capacitors.capacitances[idx]
}

/// The current of 1 V across `X1`, whichever program the deck names.
fn x_line_current(source: &str, subcircuit: &str, instance: &str) -> f64 {
    let deck =
        format!("x line multiplier\n{source}\nVd d 0 1\n{subcircuit}\n{instance}\n.op\n.end\n");
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("operating point solves");
    let source = result
        .branch_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("vd"))
        .expect("the source has a branch");
    -result.branch_currents[source]
}

/// LTspice 26.1.1 and QSPICE batch: an `m=` on an `X` line scales nothing
/// unless the subcircuit declares `m`, where it is an ordinary parameter. A
/// native deck keeps the hierarchy multiplier that ngspice and Xyce give it.
#[test]
fn a_drawn_deck_leaves_an_undeclared_subcircuit_m_as_a_parameter() {
    let plain = ".subckt rr a b\nR1 a b 1k\n.ends";
    let declared = ".subckt rr a b params: m=1\nR1 a b {1k/m}\n.ends";
    let unused = ".subckt rr a b params: m=1\nR1 a b 1k\n.ends";
    let nested = ".subckt in a b\nR1 a b 1k\n.ends\n.subckt rr a b\nX2 a b in m=3\n.ends";
    for source in [
        ".options rspice_source=ltspice",
        ".options rspice_source=qspice",
    ] {
        for (subcircuit, milliamps) in [(plain, 1.0), (declared, 2.0), (unused, 1.0), (nested, 1.0)]
        {
            let current = x_line_current(source, subcircuit, "X1 d 0 rr m=2");
            assert!(
                (current * 1e3 - milliamps).abs() < 1e-9,
                "{source}, {subcircuit}: {current}"
            );
        }
    }
    // A native deck multiplies; ngspice-46 and Xyce 7.10 give 2 mA here.
    assert!((x_line_current("", plain, "X1 d 0 rr m=2") * 1e3 - 2.0).abs() < 1e-9);
}

#[test]
fn resistor_m_matches_explicit_parallel_copies() {
    let with_m = "\
* divider with m
v1 in 0 dc 10
r1 in out 3k m=3
r2 out 0 1k
.op
.end
";
    let explicit = "\
* divider with explicit parallel resistors
v1 in 0 dc 10
r1a in out 3k
r1b in out 3k
r1c in out 3k
r2 out 0 1k
.op
.end
";
    let vm = op_voltage(with_m, "out");
    let ve = op_voltage(explicit, "out");
    assert!(
        (vm - ve).abs() < 1e-12,
        "m=3 resistor must equal three parallel copies: {vm} vs {ve}"
    );
}

/// A negative `m` on a resistor is a negative conductance `m/R`, the same
/// element as a negative `R`. ngspice-46 and LTspice 26.1.1 agree:
/// `i(v1)` = 0.5 mA and `i(v3)` = 2 mA.
#[test]
fn resistor_negative_m_is_a_negative_conductance() {
    let deck = "\
* negative resistance and negative multiplicity
v1 a 0 1
r1 a 0 -2k
v3 c 0 1
r3 c 0 1k m=-2
.op
.end
";
    assert_eq!(resistor_conductance(deck, "r3"), -2.0e-3);
    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = Engine::default()
        .run_dc_op(&netlist)
        .expect("operating point solves");
    for (source, expected) in [("v1", 0.5e-3), ("v3", 2.0e-3)] {
        let current = op
            .branch_current_named(source)
            .unwrap_or_else(|| panic!("i({source}) missing"));
        assert!(
            (current - expected).abs() <= 1.0e-12,
            "i({source}) = {current:e}, want {expected:e}"
        );
    }
}

#[test]
fn diode_m_matches_explicit_parallel_copies() {
    let with_m = "\
* diode with m
v1 in 0 dc 5
r1 in a 1k
d1 a 0 dmod m=2
.model dmod D IS=1e-14 N=1.5
.op
.end
";
    let explicit = "\
* explicit parallel diodes
v1 in 0 dc 5
r1 in a 1k
d1a a 0 dmod
d1b a 0 dmod
.model dmod D IS=1e-14 N=1.5
.op
.end
";
    let vm = op_voltage(with_m, "a");
    let ve = op_voltage(explicit, "a");
    assert!(
        (vm - ve).abs() < 1e-9,
        "m=2 diode must equal two parallel copies: {vm} vs {ve}"
    );
}

/// A LEVEL=3 diode drawn with W/L and `M=2` is two parallel copies of the
/// drawn junction, area and sidewall alike. The reference is the current
/// ngspice-47 gives the two explicit M=1 copies of this deck (`ngspice_con -b`,
/// `print i(v2)`): -1.187196291e-3 A. ngspice-47 itself gives -2.374392580e-3
/// A for `M=2` (M applied twice) and ngspice pre-master-48, which carries the
/// fix (commit 8533ad9fb), -1.187196290e-3 A. QSPICE scales W/L by M² too;
/// LTspice 26.1.1 and Xyce 7.10 reject a LEVEL=3 diode.
#[test]
fn diode_level3_drawn_m_matches_explicit_parallel_copies() {
    let deck = "\
* diode LEVEL=3 W/L with M=2 against two M=1 copies, 0.6 V
V1 a 0 0.6
D1 a 0 dl3 W=10u L=10u M=2
V2 b 0 0.6
D2 b 0 dl3 W=10u L=10u
D3 b 0 dl3 W=10u L=10u
.model dl3 D(LEVEL=3 IS=1e-4 JSW=1e-9 CJ=1e-3 CJSW=1e-9)
.op
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = Engine::default()
        .run_dc_op(&netlist)
        .expect("operating point solves");
    let current = |source: &str| {
        let idx = op
            .branch_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(source))
            .unwrap_or_else(|| panic!("{source} missing from OP result"));
        op.branch_currents[idx]
    };
    // The two sides converge independently, to the solver's current
    // tolerance (5e-10 relative here, as in ngspice); M=1 vs M² is 2x.
    let (with_m, copies) = (current("v1"), current("v2"));
    assert!(
        (with_m - copies).abs() <= 1e-8 * copies.abs(),
        "M=2 must equal two parallel copies: {with_m:e} vs {copies:e}"
    );
    // The area and perimeter give 10 fA + 40 fA per copy. Match
    // ngspice's measured current at its k/q, then check the SI run.
    use rspice_core::constants::PhysicalConstants;
    let current_at = |constants: PhysicalConstants| {
        -2.0 * (10e-15 + 40e-15) * (0.6 / constants.thermal_voltage(300.15)).exp_m1()
    };
    let measured = -1.187196291e-3_f64;
    assert!((current_at(PhysicalConstants::NGSPICE_46) - measured).abs() <= 1e-6 * measured.abs());
    let reference = current_at(PhysicalConstants::CODATA_2018);
    assert!(
        (with_m - reference).abs() <= 1e-6 * reference.abs(),
        "M=2: ours {with_m:.9e} vs SI {reference:.9e}"
    );
}

#[test]
fn diode_area_scales_like_multiplicity_for_lumped_junction() {
    let with_area = "\
* diode with area
v1 in 0 dc 5
r1 in a 1k
d1 a 0 dmod 2
.model dmod D IS=1e-14 N=1.5
.op
.end
";
    let with_m = "\
* diode with m
v1 in 0 dc 5
r1 in a 1k
d1 a 0 dmod m=2
.model dmod D IS=1e-14 N=1.5
.op
.end
";
    let va = op_voltage(with_area, "a");
    let vm = op_voltage(with_m, "a");
    assert!(
        (va - vm).abs() < 1e-12,
        "positional AREA and m must scale the lumped junction identically: {va} vs {vm}"
    );
}

#[test]
fn diode_series_resistance_participates_in_dc_solution() {
    // 5V through 1k into a diode whose model declares RS=100. If RS is
    // honored, the junction sees less voltage than the RS=0 case and the
    // anode node (in front of RS) sits measurably higher.
    let rs_deck = "\
* diode with series resistance
v1 in 0 dc 5
r1 in a 1k
d1 a 0 dmod
.model dmod D IS=1e-14 N=1.5 RS=100
.op
.end
";
    let no_rs_deck = "\
* diode without series resistance
v1 in 0 dc 5
r1 in a 1k
d1 a 0 dmod
.model dmod D IS=1e-14 N=1.5
.op
.end
";
    let v_rs = op_voltage(rs_deck, "a");
    let v_no = op_voltage(no_rs_deck, "a");
    assert!(
        v_rs > v_no + 0.05,
        "RS=100 must raise the anode voltage above the RS=0 case: {v_rs} vs {v_no}"
    );

    // And the explicit-equivalent topology must match exactly.
    let explicit = "\
* diode with explicit external 100 ohm
v1 in 0 dc 5
r1 in a 1k
rser a aj 100
d1 aj 0 dmod
.model dmod D IS=1e-14 N=1.5
.op
.end
";
    let v_explicit = op_voltage(explicit, "a");
    assert!(
        (v_rs - v_explicit).abs() < 1e-9,
        "internal RS must equal an explicit series resistor: {v_rs} vs {v_explicit}"
    );
}

#[test]
fn mesa_and_hfet_m_match_parallel_channels_gates_and_charges() {
    let engine = Engine::default();
    for (family, sign) in [("NMF", 1.0), ("PMF", -1.0)] {
        for model in [
            "2",
            "3",
            "4",
            "5 CDS=1p",
            "5 CDS=1p GATEMOD=1",
            "6 CDS=1p GGR=40",
        ] {
            let solve = |copies| {
                let mut deck = format!(
                    "Parallel Schottky FETs\nVD d 0 {} AC 0.25\nVG g 0 {} AC 1\n\
                     .model ZM {family}(LEVEL={model} VTO=.1 RD=2 RS=1)\n",
                    sign * 0.8,
                    sign * 0.45
                );
                for n in 1..=copies {
                    deck.push_str(&format!("Z{n} d g 0 ZM W=20u L=1u M={}\n", 3 / copies));
                }
                let net = Netlist::parse(&(deck + ".end\n")).unwrap();
                let op = engine.run_dc_op(&net).unwrap();
                let ac = &engine.run_ac(&net, &[1e7]).unwrap()[0];
                ["VD", "VG"].map(|name| {
                    let i = op
                        .branch_names
                        .iter()
                        .position(|b| b.eq_ignore_ascii_case(name))
                        .unwrap();
                    assert!(ac.branch_names[i].eq_ignore_ascii_case(name));
                    [op.branch_currents[i], ac.currents[i].re, ac.currents[i].im]
                })
            };
            let (actual, expected) = (solve(1), solve(3));
            for (a, b) in actual
                .into_iter()
                .flatten()
                .zip(expected.into_iter().flatten())
            {
                assert!(
                    (a - b).abs() <= 1e-14 + 1e-6 * b.abs(),
                    "{family} {model}: {a} vs {b}"
                );
            }
        }
    }
}

#[test]
fn subcircuit_x_multiplicity_scales_passives() {
    let deck = "\
* x-line multiplicity
v1 in 0 dc 1
x1 in 0 cell m=3
.subckt cell a b
r1 a b 3k
c1 a b 1p
.ends
.op
.end
";
    let g = resistor_conductance(deck, "x1.r1");
    assert!(
        (g - 3.0 / 3000.0).abs() < 1e-15,
        "X m=3 must triple the subcircuit resistor conductance, got {g}"
    );
    let c = capacitance_of(deck, "x1.c1");
    assert!(
        (c - 3e-12).abs() < 1e-24,
        "X m=3 must triple the subcircuit capacitance, got {c}"
    );
}

#[test]
fn nested_subcircuit_multiplicity_composes_multiplicatively() {
    let deck = "\
* nested multiplicity
v1 in 0 dc 1
x1 in 0 outer m=2
.subckt outer a b
x2 a b inner m=3
.ends
.subckt inner a b
r1 a b 6k
.ends
.op
.end
";
    let g = resistor_conductance(deck, "x1.x2.r1");
    assert!(
        (g - 6.0 / 6000.0).abs() < 1e-15,
        "nested m=2 * m=3 must compose to 6 parallel copies, got conductance {g}"
    );
}

#[test]
fn inherited_m_never_rebinds_an_inner_formal_m() {
    for (binding, milliamps) in [("", 2.0), ("m=4", 0.5)] {
        let body = format!(
            ".subckt outer a\nX2 a inner {binding}\n.ends\n\
             .subckt inner a m=1\nR1 a 0 {{1k*m}}\n.ends"
        );
        for instances in ["X1 d outer m=2", "X1 d outer\nX2 d outer"] {
            let current = x_line_current("", &body, instances);
            assert!(
                (current * 1e3 - milliamps).abs() < 1e-9,
                "{body}: {current}"
            );
        }
    }
}

fn parallel_pair(body: &str, load: &str) -> [String; 2] {
    ["X1 a b cell m=2", "X1 a b cell\nX2 a b cell"].map(|instances| {
        format!(
            "two parallel cells\nV1 a 0 1 AC 1\nRo b {load} 1k\n{instances}\n\
             .subckt cell a b\n{body}\n.ends\n.end\n"
        )
    })
}

#[test]
fn current_controls_read_one_copy_before_the_outputs_are_combined() {
    // Each sense branch conducts 1 mA. A nonlinear read must square 1 mA,
    // and a current switch with a 1.5 mA threshold stays off.
    for (source, load, expected) in [
        ("F1 b 0 VS 2", "0", -4.0),
        ("H1 d 0 VS 1k\nRd d b 1k", "0", 2.0 / 3.0),
        ("B1 b 0 I=I(VS)*I(VS)*1k", "0", -2.0),
        ("B1 d 0 V=I(VS)*1k\nRd d b 1k", "0", 2.0 / 3.0),
        (
            "W1 b 0 VS sm\n.model sm CSW(ron=1k roff=1meg it=1.5m)",
            "a",
            1.0 / 1.002,
        ),
    ] {
        let body = format!("R1 a c 1k\nVS c 0 0\n{source}");
        for deck in parallel_pair(&body, load) {
            let voltage = op_voltage(&deck, "b");
            assert!((voltage - expected).abs() < 1e-7, "{deck}: {voltage}");
        }
    }
}

#[test]
fn a_control_can_read_its_own_childs_independent_sense_branch() {
    for control in ["F1 b 0 X3.VS 2", "B1 b 0 I=I(X3.VS)*2"] {
        let body = format!("{control}\nX3 a inner");
        for deck in parallel_pair(&body, "0") {
            let deck = deck.replace("\n.end\n", "\n.subckt inner a\nS1 a c a 0 sm\n.model sm SW(ron=1k roff=1meg vt=.5)\nVS c 0 0\n.ends\n.end\n");
            assert!((op_voltage(&deck, "b") + 4.0).abs() < 1e-8, "{deck}");
        }
    }
}

#[test]
fn a_parallel_winding_starts_with_the_sum_of_its_initial_currents() {
    for winding in ["1m IC=1m", "1m IC={seed}", "1m JAMOD IC={seed}"] {
        let deck = format!(
            "inductor startup\nX1 out cell m=2\nR1 out 0 1k\n.subckt cell b seed=1m\nL1 b 0 {winding}\n.ends\n.model JAMOD CORE\n.tran 10n 1u uic\n.end"
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let result = Engine::default().run_tran(&netlist, 1e-6, 1e-8).unwrap();
        let branch = result
            .branch_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("X1.L1"))
            .unwrap();
        let current = result.branch_currents[branch][0];
        assert!((current - 2e-3).abs() < 1e-12, "{deck}: {current}");
    }
}

#[test]
fn parallel_lines_and_nonlinear_controls_match_explicit_small_signal_response() {
    for body in [
        "T1 a 0 b 0 Z0=1000 TD=10u",
        "R1 a c 1k\nVS c 0 0\nB1 b 0 I=I(VS)*I(VS)*1k",
    ] {
        let [combined, separate] = parallel_pair(body, "0").map(|deck| {
            let netlist = Netlist::parse(&deck).unwrap();
            let ac = Engine::default()
                .run_ac(&netlist, &[1e4])
                .unwrap()
                .remove(0);
            let index = ac
                .node_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case("b"))
                .unwrap();
            ac.voltages[index]
        });
        assert!(
            (combined - separate).norm() < 1e-8,
            "{body}: {combined} vs {separate}"
        );
        if body.starts_with('R') {
            assert!((combined.re + 4.0).abs() < 1e-8, "{combined}");
        }
    }
}

#[test]
fn model_backed_core_windings_match_parallel_ac_copies() {
    for (kind, winding) in [
        ("CORE", "1m JAMOD"),
        ("JA", "JAMOD 1m"),
        ("JILES", "L=1m JAMOD"),
        ("JILESATHERTON", "JAMOD L=1m"),
    ] {
        let turns = if kind == "JA" { "" } else { "n=10" };
        let [combined, direct, separate] = ["X1 p cell M=2", "X1 p cell count=2", "X1 p cell\nX2 p cell"].map(|instances| {
            let deck = format!(
                "parallel magnetic cores\nV1 in 0 .2 AC 1\nR1 in p 1\n{instances}\n\
                 .subckt cell p count=1\nR2 p m {{1/count}}\nL1 m 0 {winding} MULT={{count}}\n\
                 .model JAMOD {kind} ms=1e6 a=100 k=100 c=.1 alpha=1e-6 area=1e-4 len=.1 {turns}\n.ends\n.end\n"
            );
            let netlist = Netlist::parse(&deck).unwrap();
            let ac = Engine::default().run_ac(&netlist, &[1e3]).unwrap().remove(0);
            let index = ac.node_names.iter().position(|n| n.eq_ignore_ascii_case("p")).unwrap();
            ac.voltages[index]
        });
        for scaled in [combined, direct] {
            assert!(
                (scaled - separate).norm() < 1e-10,
                "{kind}: {scaled} vs {separate}"
            );
        }
    }
}

#[test]
fn native_junction_devices_reject_invalid_instance_scaling_and_temperature() {
    for (instance, card) in [
        ("D1 d 0 dm", "dm D"),
        ("Q1 d g 0 qb", "qb NPN"),
        ("J1 d g 0 jf", "jf NJF(RD=1e9)"),
        ("Z1 d g 0 zf", "zf NMF(LEVEL=5)"),
    ] {
        let build = |params: &str| {
            let deck = format!(
                "junction validation\nVd d 0 .55\nVg g 0 .5\n{instance} {params}\n.model {card}\n.end\n"
            );
            Engine::default().build_circuit(&Netlist::parse(&deck).unwrap())
        };
        for param in [
            "M=0",
            "MULT=-1",
            "M=1e400",
            "AREA=0",
            "AREA=-1",
            "AREA=1e200 M=1e200",
            "AREA=1e-200 M=1e-200",
            "TEMP=-273.15",
            "TEMP=1e400",
            "DTEMP=-350",
        ] {
            let error = build(param)
                .err()
                .unwrap_or_else(|| panic!("{instance} accepted {param}"));
            assert!(error.to_string().contains(&instance[..2]), "{error}");
        }
        if instance.starts_with(['J', 'Z']) {
            for param in ["W=0", "L=-1u", "NF=1e400"] {
                assert!(build(param).is_err(), "{instance} accepted {param}");
            }
        }
        if instance.starts_with('J') {
            assert!(build("W=1e300 L=1e-200").is_err());
            assert!(build("W=1e-300 L=1e200").is_err());
            // W/L alone overflows. W*NF/L is 1e9, making RD one ohm.
            let circuit = build("W=1e200 L=1e-109 NF=1e-300").unwrap();
            assert!((circuit.resistor_storage().conductances[0] - 1.0).abs() < 1e-12);
        }
        if instance.starts_with('Z') {
            for param in [
                "W=1e200 NF=1e200",
                "W=1e200 L=1e200",
                "TS=-273.15",
                "TD=1e400",
            ] {
                assert!(build(param).is_err(), "{instance} accepted {param}");
            }
            build("TS=-40 TD=125 TEMP=30 DTEMP=5").unwrap();
        }
        // TEMP wins even when the unused offset alone would give a negative kelvin value.
        build("TEMP=27 DTEMP=-350 M=2").unwrap();
    }
}

#[test]
fn magnetic_winding_refuses_invalid_multiplicity() {
    for copies in ["0", "-1", "1e308"] {
        let deck =
            format!("invalid winding\nL1 p 0 1m JAMOD M={copies}\n.model JAMOD CORE len=2\n.end\n");
        let netlist = Netlist::parse(&deck).unwrap();
        let error = Engine::default()
            .build_circuit(&netlist)
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains("L1") && error.contains("multiplicity"),
            "{error}"
        );
    }
}

#[test]
fn parallel_switches_preserve_the_authored_path_and_independent_state() {
    let body = "S1 a c a 0 sm\nR1 c b 500\n.model sm SW(ron=500 roff=1meg vt=.5)";
    let [combined, separate] = parallel_pair(body, "0");
    for deck in [&combined, &separate] {
        let netlist = Netlist::parse(&deck.replace("1 AC 1", "PWL(0 0 1u 1)")).unwrap();
        let result = Engine::default().run_tran(&netlist, 1e-6, 1e-8).unwrap();
        for (node, expected) in [("b", 2.0 / 3.0), ("X1.c", 5.0 / 6.0)] {
            let index = result
                .node_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case(node))
                .unwrap();
            let voltage = *result.voltages[index].last().unwrap();
            assert!(
                (voltage - expected).abs() < 1e-7,
                "{deck}: {node}={voltage}"
            );
        }
    }
}

#[test]
fn a_hierarchical_device_step_updates_each_copy_of_its_switch_cell() {
    let body = "S1 a c a 0 sm\nR1 c b 500\n.model sm SW(ron=500 roff=1meg vt=.5)";
    let [combined, _] = parallel_pair(body, "0");
    let deck =
        Netlist::parse(&combined.replace("\n.end\n", "\n.step X1:R1:R list 1500\n.end\n")).unwrap();
    let rspice_core::netlist::AnalysisCommand::Step(step) = &deck.analyses[0] else {
        panic!("missing .step")
    };
    let engine = Engine::default();
    let stepped = engine
        .step_netlists_for_command(&deck, step, &[1500.0])
        .unwrap();
    let result = engine.run_dc_op(&stepped[0].1).unwrap();
    // Two paths of 500 Ω + 1.5 kΩ in parallel drive a 1 kΩ load.
    assert!((result.try_voltage_named("b").unwrap() - 0.5).abs() < 1e-9);
}

#[test]
fn replicated_controls_preserve_independent_thermal_noise() {
    for body in [
        "R1 a c 1k\nVS c 0 0\nF1 a 0 VS 2",
        "S1 a b a 0 sm\n.model sm SW(ron=1k roff=1meg vt=.5)",
    ] {
        let [combined, separate] = parallel_pair(body, "0").map(|deck| {
            Engine::default()
                .run_port_noise_correlation_with_abort(
                    &Netlist::parse(&deck).unwrap(),
                    &["V1".into()],
                    &[1e3],
                    300.15,
                    &rspice_core::NoAbort,
                )
                .unwrap()[0]
                .current_correlation[0][0]
                .re
        });
        assert!(
            separate > 0.0 && (combined / separate - 1.0).abs() < 1e-9,
            "{body}: {combined} vs {separate}"
        );
    }
}

#[test]
fn hierarchical_sweep_drives_each_copy_of_the_authored_source() {
    let deck = "swept source inside a replicated cell
X1 out outer m=2
Rout out 0 1k
.subckt outer out
X2 c inner
S1 c out c 0 sm
.model sm SW(ron=1k roff=1meg vt=-1)
.ends
.subckt inner c
Vdrive d 0 0
R1 d c 1k
Itrim 0 c 0 m=3
.ends
.end";
    let netlist = Netlist::parse(deck).unwrap();
    // Each path is equivalent to 2k driven by Vdrive + 3*Itrim*1k.
    for (source, stop, gain) in [("X1.X2.Vdrive", 1.0, 0.5), ("x1.x2.itrim", 1e-3, 1500.0)] {
        let points = Engine::default()
            .run_dc_sweep(&netlist, source, 0.0, stop, stop)
            .unwrap();
        assert_eq!(points.len(), 2);
        for (level, result) in points {
            let index = result
                .node_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case("out"))
                .unwrap();
            let voltage = result.node_voltages[index];
            assert!(
                (voltage - gain * level).abs() < 1e-8,
                "{source}={level}: {voltage}"
            );
        }
    }
}

#[test]
fn x_multiplier_must_be_positive_and_support_the_selected_body() {
    let simple = ".subckt cell d\nR1 d 0 1k\n.ends";
    assert!((x_line_current("", simple, "X1 d cell m=1.5") - 1.5e-3).abs() < 1e-12);
    for (multiplier, body, expected) in [
        ("0", simple, "invalid multiplicity"),
        ("-1", simple, "invalid multiplicity"),
        (
            "1.5",
            ".subckt cell d\nS1 d 0 d 0 sm\n.model sm SW(ron=1k roff=1meg vt=.5)\n.ends",
            "whole number",
        ),
    ] {
        let deck = format!("invalid M\nV1 d 0 1\nX1 d cell m={multiplier}\n{body}\n.end");
        let error = Netlist::parse(&deck)
            .and_then(|deck| flatten_netlist(&deck))
            .unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains(expected) && message.to_ascii_uppercase().contains("X1"),
            "{error}"
        );
    }
}

#[test]
fn x_multiplicity_scales_current_sources() {
    let with_m = "\
* current source inside multiplied subckt
x1 out 0 cell m=4
r1 out 0 1k
.subckt cell a b
i1 b a dc 1m
.ends
.op
.end
";
    let v = op_voltage(with_m, "out");
    assert!(
        (v - 4.0).abs() < 1e-9,
        "m=4 over a 1mA source into 1k must give 4V, got {v}"
    );
}

#[test]
fn subcircuit_declaring_formal_m_keeps_parameter_semantics() {
    // The author owns the name M here: it sizes the resistor expression and
    // must NOT be hijacked as a parallel multiplier.
    let deck = "\
* formal m parameter
v1 in 0 dc 1
x1 in 0 cell m=5
.subckt cell a b m=1
r1 a b {1k*m}
.ends
.op
.end
";
    let g = resistor_conductance(deck, "x1.r1");
    assert!(
        (g - 1.0 / 5000.0).abs() < 1e-15,
        "formal M must behave as an ordinary parameter (R=5k), got conductance {g}"
    );
}

#[test]
fn capacitor_and_inductor_instance_m() {
    let deck = "\
* passive m
v1 a 0 dc 1
c1 a 0 1u m=4
l1 a 0 10m m=5
.op
.end
";
    let c = capacitance_of(deck, "c1");
    assert!(
        (c - 4e-6).abs() < 1e-18,
        "capacitor m=4 must quadruple capacitance, got {c}"
    );

    let netlist = Netlist::parse(deck).expect("deck parses");
    let circuit = Engine::default()
        .build_circuit(&netlist)
        .expect("circuit builds");
    let inductors = circuit.inductor_storage();
    let idx = inductors
        .names
        .iter()
        .position(|n| n.eq_ignore_ascii_case("l1"))
        .expect("inductor stored");
    let l = inductors.inductances[idx];
    assert!(
        (l - 2e-3).abs() < 1e-15,
        "inductor m=5 must divide inductance to 2mH, got {l}"
    );
}

#[test]
fn xyce_vccs_and_behavioral_current_multiplicity_scale_the_complete_source() {
    let linear = "\
* linear VCCS multiplicity
vctrl ctrl 0 dc 1
g1 out 0 ctrl 0 2m m=4
r1 out 0 1k
.op
.end
";
    let behavioral = "\
* behavioral current multiplicity
vctrl ctrl 0 dc 1
b1 out 0 i={2m*v(ctrl)} m=4
r1 out 0 1k
.op
.end
";
    let expression_vccs = "\
* expression VCCS multiplicity
vctrl ctrl 0 dc 1
g1 out 0 cur='2m*v(ctrl)' m=4
r1 out 0 1k
.op
.end
";

    for (label, deck) in [
        ("linear G", linear),
        ("behavioral B", behavioral),
        ("expression G", expression_vccs),
    ] {
        let voltage = xyce_op_voltage(deck, "out");
        assert!(
            (voltage + 8.0).abs() < 1e-10,
            "{label} M=4 must scale both source value and derivatives: {voltage}"
        );
    }
}

#[test]
fn xyce_x_multiplicity_is_independent_of_a_formal_m_parameter() {
    let deck = "\
* Xyce reserved X-line M with explicit child M
vctrl ctrl 0 dc 1
x1 out 0 ctrl 0 cell m=10
r1 out 0 1k
.subckt cell p n cp cn m=1
b1 p n i={2m*v(cp,cn)} m='m'
.ends
.op
.end
";
    let netlist = xyce_netlist(deck);
    let flattened = flatten_netlist(&netlist).expect("hierarchy flattens");
    let source = flattened
        .iter()
        .find(|element| element.name.eq_ignore_ascii_case("x1.b1"))
        .expect("flattened B source exists");
    let ElementKind::BehavioralCurrent { multiplicity, .. } = &source.kind else {
        panic!("expected behavioral current, got {:?}", source.kind);
    };
    assert!(multiplicity.given, "the authored child M must be retained");
    assert_eq!(multiplicity.value_expr, None);
    assert_eq!(multiplicity.value, 10.0);
    assert!((xyce_op_voltage(deck, "out") + 20.0).abs() < 1e-10);
}

#[test]
fn xyce_x_multiplicity_is_inherited_and_composes_through_nested_instances() {
    let implicit = "\
* omitted child M inherits X M
x1 out 0 ctrl 0 cell m=10
vctrl ctrl 0 dc 1
r1 out 0 1k
.subckt cell p n cp cn m=1
g1 p n cp cn 2m
.ends
.op
.end
";
    let nested = "\
* nested X M factors compose
xouter out 0 ctrl 0 outer m=5
vctrl ctrl 0 dc 1
r1 out 0 1k
.subckt outer p n cp cn m=1
xinner p n cp cn inner m=2
.ends
.subckt inner p n cp cn m=1
g1 p n cur='2m*v(cp,cn)'
.ends
.op
.end
";

    for deck in [implicit, nested] {
        let netlist = xyce_netlist(deck);
        let flattened = flatten_netlist(&netlist).expect("hierarchy flattens");
        let multiplicity = flattened
            .iter()
            .find_map(|element| match &element.kind {
                ElementKind::Vccs { multiplicity, .. }
                | ElementKind::BehavioralCurrent { multiplicity, .. } => Some(multiplicity),
                _ => None,
            })
            .expect("flattened current-producing source exists");
        assert_eq!(multiplicity.value, 10.0);
        assert!(!multiplicity.given, "the child source omitted M");
        assert!((xyce_op_voltage(deck, "out") + 20.0).abs() < 1e-10);
    }
}

#[test]
fn xyce_source_multiplicity_must_be_finite_and_strictly_positive() {
    for line in [
        "b1 out 0 i={1} m=0",
        "b1 out 0 i={1} m=-1",
        "g1 out 0 ctrl 0 1m m=0",
        "g1 out 0 cur='v(ctrl)' m=-1",
        "g1 out 0 ctrl 0 1m m=1e999",
    ] {
        let deck = format!("invalid source multiplicity\n{line}\n.end\n");
        let error = Netlist::parse_with_options(
            &deck,
            NetlistParseOptions {
                expression_dialect: ExpressionDialect::Xyce,
                ..NetlistParseOptions::default()
            },
        )
        .expect_err("invalid Xyce source M must fail");
        assert!(
            error.to_string().contains("multiplicity"),
            "unexpected diagnostic for '{line}': {error}"
        );
    }
}

#[test]
fn behavioral_voltage_m_follows_the_selected_dialect() {
    let deck = "\
* B-voltage M differs between ngspice and Xyce
b1 out 0 v={1} m=3
r1 out 0 1k
.op
.end
";
    assert!((op_voltage(deck, "out") - 3.0).abs() < 1e-12);
    assert!((xyce_op_voltage(deck, "out") - 1.0).abs() < 1e-12);
}

#[test]
fn xyce_source_multiplicity_scales_ac_small_signal_derivatives() {
    let linear = "\
* linear VCCS AC multiplicity
vctrl ctrl 0 dc 0 ac 1
g1 out 0 ctrl 0 2m m=4
r1 out 0 1k
.ac lin 1 1k 1k
.end
";
    let behavioral = "\
* behavioral-current AC multiplicity
vctrl ctrl 0 dc 0 ac 1
b1 out 0 i={2m*v(ctrl)} m=4
r1 out 0 1k
.ac lin 1 1k 1k
.end
";
    for (label, deck) in [("linear G", linear), ("behavioral B", behavioral)] {
        let magnitude = xyce_ac_magnitude(deck, "out", 1.0e3);
        assert!(
            (magnitude - 8.0).abs() < 1e-9,
            "{label} AC gain must include M in the Jacobian: {magnitude}"
        );
    }
}

/// ngspice's current source takes `m` as a parallel multiplier on its DC,
/// AC and transient output (isrcload.c, isrcacld.c), and its CCCS folds `m`
/// into the gain. ngspice 46 on this deck: V(7) = 2 V, V(6) = 8 V,
/// V(9) = 2 V, |V(9)| = 2000 V at 1 kHz for AC 1, and V(10) = 2 V at 1 us.
/// RSpice dropped the current source's `m` (V(7) = 1 V) and refused it on F.
#[test]
fn ngspice_current_source_and_cccs_m_scale_every_output() {
    let deck = "\
* ngspice source multipliers
I1 0 7 dc 1m m=2
R7 7 0 1k
V4 4 0 1
VS 4 5 0
R5 5 0 1k
F1 0 6 VS 4 m=2
R6 6 0 1k
I2 0 9 dc 1m ac 1 m=2
R9 9 0 1k
I3 0 10 PWL(0 0 1u 1m) m=2
R10 10 0 1k
.end
";
    for (node, expected) in [("7", 2.0), ("6", 8.0), ("9", 2.0)] {
        let v = op_voltage(deck, node);
        assert!(
            (v - expected).abs() < 1e-9,
            "V({node}) = {v}, ngspice {expected}"
        );
    }

    let netlist = Netlist::parse(deck).expect("deck parses");
    let ac = Engine::default()
        .run_ac(&netlist, &[1.0e3])
        .expect("AC solves")
        .remove(0);
    let idx = ac
        .node_names
        .iter()
        .position(|name| name == "9")
        .expect("node 9 exists");
    let magnitude = ac.voltages[idx].norm();
    assert!(
        (magnitude - 2000.0).abs() < 1e-6,
        "|V(9)| = {magnitude}, ngspice 2000"
    );

    let tran = Engine::default()
        .run_tran(&netlist, 1.0e-6, 1.0e-8)
        .expect("transient solves");
    let idx = tran
        .node_names
        .iter()
        .position(|name| name == "10")
        .expect("node 10 exists");
    let final_voltage = *tran.voltages[idx]
        .last()
        .expect("transient emitted samples");
    assert!(
        (final_voltage - 2.0).abs() < 1e-6,
        "V(10) at 1 us = {final_voltage}, ngspice 2"
    );
}

/// ngspice's voltage source has no `m` and refuses the card; Xyce's source
/// reader accepts and ignores it, so the Xyce dialect keeps doing that.
#[test]
fn voltage_source_m_follows_the_selected_dialect() {
    let deck = "\
* voltage source M
V1 1 0 1 m=2
R1 1 0 1k
.end
";
    let error = Netlist::parse(deck).expect_err("ngspice refuses a voltage source M");
    assert!(error.to_string().contains("no M parameter"), "{error}");
    assert!((xyce_op_voltage(deck, "1") - 1.0).abs() < 1e-12);
}

#[test]
fn xyce_vccs_multiplicity_scales_transient_current() {
    let deck = "\
* VCCS transient multiplicity
vctrl ctrl 0 pwl(0 0 1u 1)
g1 out 0 ctrl 0 2m m=4
r1 out 0 1k
.tran 10n 1u
.end
";
    let netlist = xyce_netlist(deck);
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
    let result = engine
        .run_tran(&netlist, 1.0e-6, 1.0e-8)
        .expect("transient solves");
    let idx = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("out node exists");
    let final_voltage = result.voltages[idx]
        .last()
        .copied()
        .expect("transient emitted samples");
    assert!(
        (final_voltage + 8.0).abs() < 1e-6,
        "transient source current must include M: {final_voltage}"
    );
}
