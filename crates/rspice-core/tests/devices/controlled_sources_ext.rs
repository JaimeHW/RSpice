//! Extended controlled-source forms: POLY(n), VALUE={...}, TABLE {...}.
//!
//! These forms lower onto the behavioral-source engine, so the defining
//! contract is exact equivalence with the hand-written B-source carrying the
//! same mathematics, plus closed-form operating-point checks for the
//! voltage-output forms where signs are unambiguous.

use super::op_point;

use op_point::op_voltage;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::{ElementKind, Netlist, flatten_netlist};

#[test]
fn opposing_vccs_preserve_dc_and_transient_startup() {
    for deck in [
        "I1 0 p 1f\nG1 p 0 p 0 1\nG2 p 0 p 0 -1\nR1 p 0 1e15",
        "I1 0 p 1f\nG2 p 0 p 0 -1\nG1 p 0 p 0 1\nR1 p 0 1e15",
        "V1 x 0 1\nG1 0 p x 0 1e15\nG2 0 p x 0 1m\nG3 0 p x 0 -1e15\nR1 p 0 1k\nC1 p 0 1u",
        "V1 x 0 1\nG1 0 p x 0 1e15\nI1 0 p -1e15\nI2 0 p 1m\nR1 p 0 1k\nC1 p 0 1u",
    ] {
        let netlist = Netlist::parse(&format!("VCCS cancellation\n{deck}\n.end\n")).unwrap();
        let engine = Engine::default();
        let op = engine.run_dc_op(&netlist).unwrap();
        let node = op
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("p"))
            .unwrap();
        assert!((op.node_voltages[node] - 1.0).abs() < 1e-12, "{deck}");
        let result = engine.run_tran(&netlist, 1e-3, 1e-5).unwrap();
        for &v in result.try_voltage_waveform_named("p").unwrap() {
            assert!((v - 1.0).abs() < 1e-10, "{deck}: {v}");
        }
    }
}

#[test]
fn native_cccs_transient_current_is_selectable_without_physical_events() {
    use rspice_core::SpiceDialect;
    let source = Netlist::parse("F observation\nV1 n 0 PWL(0 0 1n 1 2n 0)\nR1 n 0 1k\nF1 out 0 V1 -2\nR2 out 0 1k\n.options GMIN=0\n.save v(out) i(f1)\n.end\n").unwrap();
    for dialect in [
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
        SpiceDialect::BestAvailable,
    ] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let result = engine.run_tran(&source, 2e-9, 1e-11).unwrap();
        let currents = result.try_branch_current_waveform_named("f1").unwrap();
        let voltages = result.try_voltage_waveform_named("out").unwrap();
        for ((&time, &current), &voltage) in result.time.iter().zip(currents).zip(voltages) {
            let control = if time <= 1e-9 {
                time / 1e-9
            } else {
                (2e-9 - time) / 1e-9
            };
            assert!((current - 0.002 * control).abs() < 1e-12);
            assert!((voltage + 2.0 * control).abs() < 1e-9);
        }
    }
}

#[test]
fn native_vccs_transient_current_is_selectable_without_physical_events() {
    use rspice_core::SpiceDialect;
    let source=Netlist::parse("G observation\nVREF ref 0 2\nV1 ctrl ref PWL(0 0 1n 1 2n 0)\nG1 out 0 ctrl ref -2m\nR1 out 0 1k\n.options GMIN=0\n.save v(out) i(g1)\n.end\n").unwrap();
    for dialect in [
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
        SpiceDialect::BestAvailable,
    ] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let result = engine.run_tran(&source, 2e-9, 1e-11).unwrap();
        let currents = result.try_branch_current_waveform_named("g1").unwrap();
        let voltages = result.try_voltage_waveform_named("out").unwrap();
        assert_eq!(currents.len(), result.time.len());
        for ((&time, &current), &voltage) in result.time.iter().zip(currents).zip(voltages) {
            let control = if time <= 1e-9 {
                time / 1e-9
            } else {
                (2e-9 - time) / 1e-9
            };
            assert!(
                (current + 0.002 * control).abs() < 1e-12,
                "{dialect:?}: {time:e}: {current:e}"
            );
            assert!((voltage - 2.0 * control).abs() < 1e-9);
        }
    }
}

#[test]
fn poly1_polynomial_matches_closed_form() {
    // V(out) = 1 + 2*V(in) + 3*V(in)^2 with V(in) = 2 -> 17
    let deck = "\
* poly1
vin in 0 dc 2
e1 out 0 poly(1) in 0 1 2 3
rl out 0 1k
.op
.end
";
    let v = op_voltage(deck, "out");
    assert!((v - 17.0).abs() < 1e-9, "POLY(1) quadratic: got {v}");
}

#[test]
fn poly1_single_coefficient_is_linear_gain() {
    // SPICE2 rule: one coefficient is p1, not a constant.
    let deck = "\
* poly1 single coeff
vin in 0 dc 2
e1 out 0 poly(1) in 0 5
rl out 0 1k
.op
.end
";
    let v = op_voltage(deck, "out");
    assert!((v - 10.0).abs() < 1e-9, "single-coefficient gain: got {v}");
}

#[test]
fn poly_coefficients_above_degree_eight_are_not_discarded() {
    // Only the ninth-degree coefficient is nonzero: 2^9 = 512.
    let coefficients = format!("{}1", "0 ".repeat(9));
    for (source, controls, expected) in [
        ("E1", "in 0", 512.0),
        ("G1", "in 0", -512.0),
        ("H1", "Vsense", 512.0),
        ("F1", "Vsense", -512.0),
    ] {
        let deck = format!(
            "ninth degree polynomial\nVin in 0 2\nIin 0 sense 2\nVsense sense 0 0\n\
             {source} out 0 POLY(1) {controls} {coefficients}\nRout out 0 1\n.end\n"
        );
        let actual = op_voltage(&deck, "out");
        assert!((actual - expected).abs() < 1e-8, "{source}: {actual}");
    }
}

#[test]
fn poly_many_controls_with_few_coefficients_uses_bounded_work() {
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let controls = "in 0 ".repeat(4096);
            let deck = format!(
                "wide polynomial\nVin in 0 3\nE1 out 0 POLY(4096) {controls}0 2\nRout out 0 1k\n.end\n"
            );
            assert!((op_voltage(&deck, "out") - 6.0).abs() < 1e-10);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn poly_impossible_dimensions_are_rejected_before_allocation() {
    for name in ["E1", "G1", "H1", "F1"] {
        for dimension in [0, usize::MAX] {
            let deck = format!("invalid dimension\n{name} out 0 POLY({dimension}) in 0 1\n.end\n");
            let error = Netlist::parse(&deck).expect_err("invalid dimension must be refused");
            assert!(error.to_string().contains("POLY"), "{error}");
        }
    }
}

#[test]
fn poly2_cross_term_is_a_multiplier() {
    // Coefficient layout for POLY(2): p0 p1*v1 p2*v2 p3*v1^2 p4*v1*v2 ...
    // p4 = 1 alone makes the source an analog multiplier.
    let deck = "\
* poly2 multiplier
va a 0 dc 3
vb b 0 dc 4
e1 out 0 poly(2) a 0 b 0 0 0 0 0 1
rl out 0 1k
.op
.end
";
    let v = op_voltage(deck, "out");
    assert!((v - 12.0).abs() < 1e-9, "POLY(2) cross term: got {v}");
}

#[test]
fn poly3_weighted_summer() {
    // Linear-only POLY(3): 0.5 + 1*v1 + 2*v2 + 3*v3, with 1V, 2V, 3V inputs.
    let deck = "\
* poly3 summer
v1 a 0 dc 1
v2 b 0 dc 2
v3 c 0 dc 3
e1 out 0 poly(3) a 0 b 0 c 0 0.5 1 2 3
rl out 0 1k
.op
.end
";
    let v = op_voltage(deck, "out");
    assert!((v - 14.5).abs() < 1e-9, "POLY(3) summer: got {v}");
}

#[test]
fn value_form_matches_expression() {
    let deck = "\
* value form
vin in 0 dc 2
e1 out 0 value={3*v(in)+1}
rl out 0 1k
.op
.end
";
    let v = op_voltage(deck, "out");
    assert!((v - 7.0).abs() < 1e-9, "VALUE expression: got {v}");
}

#[test]
fn table_form_interpolates_and_clamps() {
    // Inside the table: linear interpolation between (-1,-5) and (1,5).
    let inside = "\
* table inside
vin in 0 dc 0.5
e1 out 0 table {v(in)} = (-1,-5) (1,5)
rl out 0 1k
.op
.end
";
    let v = op_voltage(inside, "out");
    assert!((v - 2.5).abs() < 1e-9, "TABLE interpolation: got {v}");

    // Beyond the last breakpoint: PSpice semantics clamp to the endpoint.
    let clamped = "\
* table clamped
vin in 0 dc 3
e1 out 0 table {v(in)} = (-1,-5) (1,5)
rl out 0 1k
.op
.end
";
    let v = op_voltage(clamped, "out");
    assert!((v - 5.0).abs() < 1e-9, "TABLE endpoint clamp: got {v}");

    let clamped_low = "\
* table clamped low
vin in 0 dc -3
e1 out 0 table {v(in)} = (-1,-5) (1,5)
rl out 0 1k
.op
.end
";
    let v = op_voltage(clamped_low, "out");
    assert!((v + 5.0).abs() < 1e-9, "TABLE low endpoint clamp: got {v}");
}

#[test]
fn bsource_pwl_extrapolates_like_ngspice() {
    let deck = "\
* ngspice expression pwl endpoint extrapolation
b1 n1 0 v={pwl(-100, -10, -8, 2, 4, 12, 9, 22, 19)}
b2 n2 0 v={pwl(0.5, -10, -8, 2, 4, 12, 9, 22, 19)}
b3 n3 0 v={pwl(6.0, -10, -8, 2, 4, 12, 9, 22, 19)}
b4 n4 0 v={pwl(100, -10, -8, 2, 4, 12, 9, 22, 19)}
r1 n1 0 1k
r2 n2 0 1k
r3 n3 0 1k
r4 n4 0 1k
.op
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let op = engine.run_dc_op(&netlist).expect("operating point solves");
    let voltage = |node: &str| {
        let index = op
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .unwrap_or_else(|| panic!("node {node} missing from OP result"));
        op.node_voltages[index]
    };

    let expectations = [("n1", -98.0), ("n2", 2.5), ("n3", 6.0), ("n4", 97.0)];
    for (node, expected) in expectations {
        let actual = voltage(node);
        assert!(
            (actual - expected).abs() < 1.0e-9,
            "PWL value at {node}: expected {expected}, got {actual}"
        );
    }
}

#[test]
fn cccs_poly_matches_equivalent_b_source() {
    // F POLY(1) squared term against the hand-written behavioral source with
    // identical mathematics: results must agree exactly (same engine path).
    let poly = "\
* f poly
v1 p 0 dc 3
vsense p q dc 0
r1 q 0 3k
f1 0 out poly(1) vsense 0 0 1e3
rl out 0 1k
.op
.end
";
    let behavioral = "\
* b equivalent
v1 p 0 dc 3
vsense p q dc 0
r1 q 0 3k
b1 0 out i=(1e3)*(i(vsense))*(i(vsense))
rl out 0 1k
.op
.end
";
    let vp = op_voltage(poly, "out");
    let vb = op_voltage(behavioral, "out");
    assert!(
        (vp - vb).abs() < 1e-12,
        "F POLY must equal equivalent B source: {vp} vs {vb}"
    );
    // And the magnitude is the closed form (1mA)^2 * 1e3 * 1k = 1V.
    assert!((vp.abs() - 1.0).abs() < 1e-9, "F POLY magnitude: got {vp}");
}

#[test]
fn ccvs_poly_matches_closed_form() {
    // H POLY(1): V(out) = 2000 * I(vsense)^2 = 2000 * (1mA)^2 ... use linear
    // term instead for an unambiguous closed form: rm = 2k -> 2V at 1mA.
    let deck = "\
* h poly linear
v1 p 0 dc 3
vsense p q dc 0
r1 q 0 3k
h1 out 0 poly(1) vsense 0 2k
rl out 0 1k
.op
.end
";
    let v = op_voltage(deck, "out");
    assert!((v - 2.0).abs() < 1e-9, "H POLY linear: got {v}");
}

#[test]
fn linear_forms_keep_dedicated_fast_paths() {
    let deck = "\
* linear controlled sources stay linear
vin in 0 dc 1
vs a b dc 0
e1 e_out 0 in 0 2
g1 g_out 0 in 0 1m
f1 f_out 0 vs 2
h1 h_out 0 vs 1k
r1 a 0 1k
r2 b 0 1k
re e_out 0 1k
rg g_out 0 1k
rf f_out 0 1k
rh h_out 0 1k
.op
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let mut counts = (0, 0, 0, 0);
    for element in &netlist.elements {
        match element.kind {
            ElementKind::Vcvs { .. } => counts.0 += 1,
            ElementKind::Vccs { .. } => counts.1 += 1,
            ElementKind::Cccs { .. } => counts.2 += 1,
            ElementKind::Ccvs { .. } => counts.3 += 1,
            _ => {}
        }
    }
    assert_eq!(
        counts,
        (1, 1, 1, 1),
        "plain linear E/G/F/H must keep their dedicated element kinds"
    );
}

#[test]
fn subckt_linear_controlled_sources_remap_control_nodes() {
    let deck = "\
* subckt controlled-source control nodes
.subckt wrap p out
eprobe eout 0 p 0 1
gprobe out 0 p 0 1m
.ends wrap
vin in 0 dc 1
x1 in out wrap
rl out 0 1k
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let flat = flatten_netlist(&netlist).expect("flatten succeeds");

    let mut saw_vcvs = false;
    let mut saw_vccs = false;
    for element in flat {
        match element.kind {
            ElementKind::Vcvs { control_nodes, .. }
                if element.name.eq_ignore_ascii_case("x1.eprobe") =>
            {
                assert!(control_nodes.0.eq_ignore_ascii_case("in"));
                assert_eq!(control_nodes.1, "0");
                saw_vcvs = true;
            }
            ElementKind::Vccs { control_nodes, .. }
                if element.name.eq_ignore_ascii_case("x1.gprobe") =>
            {
                assert!(control_nodes.0.eq_ignore_ascii_case("in"));
                assert_eq!(control_nodes.1, "0");
                saw_vccs = true;
            }
            _ => {}
        }
    }

    assert!(saw_vcvs, "flattened VCVS not found");
    assert!(saw_vccs, "flattened VCCS not found");
}

#[test]
fn value_form_matches_linear_gain_in_ac() {
    // Behavioral lowering must be exact in AC as well: E VALUE={2*v(in)}
    // and the dedicated linear VCVS with gain 2 see identical small-signal
    // magnitudes across the band.
    let value_form = "\
* e value ac
vin in 0 dc 1 ac 1
e1 out 0 value={2*v(in)}
rl out 0 1k
cl out 0 1n
.end
";
    let linear_form = "\
* e linear ac
vin in 0 dc 1 ac 1
e1 out 0 in 0 2
rl out 0 1k
cl out 0 1n
.end
";
    let engine = Engine::new(SimulationConfig::default());
    let freqs = [1e3, 1e5, 1e7];
    let value_results = engine
        .run_ac(&Netlist::parse(value_form).expect("parse"), &freqs)
        .expect("value-form AC runs");
    let linear_results = engine
        .run_ac(&Netlist::parse(linear_form).expect("parse"), &freqs)
        .expect("linear-form AC runs");

    for (value_result, linear_result) in value_results.iter().zip(&linear_results) {
        let out_v = value_result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .expect("out node (value form)");
        let out_l = linear_result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .expect("out node (linear form)");
        let a = value_result.voltages[out_v];
        let b = linear_result.voltages[out_l];
        assert!(
            (a - b).norm() < 1e-9,
            "VALUE vs linear VCVS in AC at {} Hz: {a} vs {b}",
            value_result.frequency
        );
        assert!(
            a.norm() > 0.1,
            "behavioral source must actually drive the AC solution"
        );
    }
}

#[test]
fn vccs_value_form_matches_linear_equivalent() {
    // G VALUE={gm*V(in)} must match the dedicated linear VCCS at the OP.
    let value_form = "\
* g value
vin in 0 dc 2
g1 0 out value={2m*v(in)}
rl out 0 1k
.op
.end
";
    let linear_form = "\
* g linear
vin in 0 dc 2
g1 0 out in 0 2m
rl out 0 1k
.op
.end
";
    let vv = op_voltage(value_form, "out");
    let vl = op_voltage(linear_form, "out");
    assert!(
        (vv - vl).abs() < 1e-9,
        "G VALUE must match linear VCCS: {vv} vs {vl}"
    );
}

/// A power of a negative base is the signed power at an integer exponent,
/// the real odd root at the reciprocal of an odd integer and zero at any other
/// fractional exponent, through `^`, `**` and `pow()` alike, and a
/// node-valued exponent solves. QSPICE `.op` values.
#[test]
fn bsource_power_of_a_negative_base_solves() {
    let deck = "* negative-base powers
vin in 0 dc -2
vm8 m8 0 dc -8
vexp exponent 0 3
vthird third 0 {1/3}
bvariable variable 0 v=v(in)^v(exponent)
bfraction fraction 0 v=v(in)^2.5
bstar star 0 v=v(in)**3
bpow pow 0 v=pow(v(in),3)
broot root 0 v=v(m8)**(1/3)
bvroot vroot 0 v=v(m8)**v(third)
bproot proot 0 v=pow(v(m8),1/3)
bsquare square 0 v=v(m8)^(2/3)
.op
.end
";
    for (node, expected) in [
        ("variable", -8.0),
        ("fraction", 0.0),
        ("star", -8.0),
        ("pow", -8.0),
        ("root", -2.0),
        ("vroot", -2.0),
        ("proot", -2.0),
        ("square", 0.0),
    ] {
        let v = op_voltage(deck, node);
        assert!(
            (v - expected).abs() < 1e-9,
            "v({node}) = {v}, QSPICE {expected}"
        );
    }
}
