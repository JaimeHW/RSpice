//! End-to-end tests for `.TF` — the dot-command front door and the engine
//! analysis behind it.
//!
//! The original parity cases below were produced by the official ngspice-46
//! release binary on the identical deck (transfer_function, input
//! impedance, output impedance), so these tests pin ngspice parity, not
//! self-consistency.

use rspice_core::NoAbort;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::{AnalysisCommand, Netlist};

const TOL: f64 = 1e-9;

fn assert_close(actual: f64, expected: f64, what: &str) {
    let scale = expected.abs().max(1.0);
    assert!(
        (actual - expected).abs() <= TOL * scale,
        "{what}: got {actual}, ngspice oracle {expected}"
    );
}

#[test]
fn a_small_transconductance_survives_cancelling_parallel_sources_in_ac_and_tf() {
    // Only 1 mS remains, driving 1 kΩ from half the input voltage.
    for value in ["1e12", "1e15"] {
        let deck = Netlist::parse(&format!(
            "parallel sources\nVin in 0 DC 1 AC 1\nR1 in mid 1k\nR2 mid 0 1k\n\
             G1 out 0 mid 0 {value}\nG2 0 out mid 0 1m\nG3 0 out mid 0 {value}\n\
             Rload out 0 1k\n.end\n"
        ))
        .unwrap();
        let engine = Engine::default();
        let tf = engine
            .run_transfer_function_with_abort(&deck, "out", None, false, "vin", &NoAbort)
            .unwrap();
        let ac = &engine.run_ac(&deck, &[1e3]).unwrap()[0];
        let index = ac
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("out"))
            .unwrap();
        assert!((tf.gain - 0.5).abs() < 1e-12, "gain {}", tf.gain);
        assert!(
            (ac.voltages[index] - 0.5).norm() < 1e-12,
            "{:?}",
            ac.voltages[index]
        );
    }
}

#[test]
fn tf_keeps_differential_gain_and_port_impedances_under_common_mode() {
    // H1 raises both nodes to about 1e18 V. A one-volt drop is below
    // one ULP there but remains explicit in the R1 or V1 branch row.
    for (source, input, control, output_z) in [
        ("I1", "I1 b a 0", "R1 1e18", 1.),
        ("V1", "V1 a b 0", "V1 -1e18", 0.),
    ] {
        let netlist = Netlist::parse(&format!(
            "Port probes\n{input}\nR1 a b 1\nH1 b 0 {control}\n.end\n"
        ))
        .unwrap();
        for (p, n, gain) in [("a", "b", 1.), ("b", "a", -1.)] {
            let tf = Engine::default()
                .run_transfer_function_with_abort(&netlist, p, Some(n), false, source, &NoAbort)
                .unwrap();
            assert!((tf.gain - gain).abs() < TOL);
            assert!((tf.input_impedance - 1.).abs() < TOL);
            assert!((tf.output_impedance - output_z).abs() < TOL);
        }
    }
}

#[test]
fn tf_reads_the_incident_controlled_source_equation_under_common_mode() {
    for (drive, gain) in [
        ("E1 c d x 0 1e-18", 1e-18),
        ("H1 c d Vs 1e-18\nVs x y 0\nRy y 0 1", 1e-18),
        ("B1 c d V={1e-18*V(x)*V(x)}", 2e-18),
        ("E1 c d x 0 0.5", 0.5),
        // No shared branch equation. The difference is still representable.
        ("E1 c 0 x 0 1.000000001", 1.000000001_f64 - 1.),
    ] {
        let deck = Netlist::parse(&format!(
            "Controlled drop\nV1 x 0 1 AC 1\nE2 d 0 x 0 1\n{drive}\nR4 c d 10k\nR5 x 0 1k\n.end\n"
        ))
        .unwrap();
        for (p, n, expected) in [("c", "d", gain), ("d", "c", -gain)] {
            let tf = Engine::default()
                .run_transfer_function_with_abort(&deck, p, Some(n), false, "V1", &NoAbort)
                .unwrap();
            assert!(
                (tf.gain / expected - 1.).abs() < TOL,
                "{drive}: {}",
                tf.gain
            );
            assert!(tf.output_impedance.abs() < TOL);
        }
    }
}

#[test]
fn tf_suppresses_hierarchical_ac_drives() {
    let netlist = Netlist::parse(
        "hierarchical TF\n\
        Vin in 0 DC 0 AC 7\nR1 in out 1k\nX1 out load\n\
        .subckt load o\nVaux a 0 DC 0 AC 1\nR2 o a 1k\n\
        Iaux 0 o DC 0 AC 3\n.ends\n.end\n",
    )
    .unwrap();
    let result = Engine::new(SimulationConfig::default())
        .run_transfer_function_with_abort(&netlist, "out", None, false, "vin", &NoAbort)
        .unwrap();
    // Two equal series resistors; all other independent drives are zero.
    assert_close(result.gain, 0.5, "hierarchical divider gain");
    assert_close(
        result.input_impedance,
        2000.0,
        "hierarchical input impedance",
    );
    assert_close(
        result.output_impedance,
        500.0,
        "hierarchical output impedance",
    );
}

#[test]
fn tf_can_drive_hierarchical_sources_without_probe_name_collisions() {
    let engine = Engine::new(SimulationConfig::default());
    for (source, device, gain, impedance) in [
        ("X1.Vin", "Vin o 0 DC 0 AC 9", 1.0, 0.0),
        ("X1.Iin", "Iin 0 o DC 0 AC 9", 1000.0, 1000.0),
    ] {
        let netlist = Netlist::parse(&format!(
            "hierarchical input\n\
            X1 out input\nRload out 0 1k\n\
            ITF_ZOUT_PROBE_INTERNAL 0 out DC 0 AC 8\n\
            .subckt input o\n{device}\n.ends\n.end\n"
        ))
        .unwrap();
        let result = engine
            .run_transfer_function_with_abort(&netlist, "out", None, false, source, &NoAbort)
            .unwrap();
        assert_close(result.gain, gain, "hierarchical source gain");
        assert_close(
            result.input_impedance,
            1000.0,
            "hierarchical source impedance",
        );
        assert_close(result.output_impedance, impedance, "output impedance");
    }
}

#[test]
fn tf_command_parses_voltage_probe_forms() {
    let deck = "\
* tf parse
vin in 0 dc 1
r1 in out 1k
r2 out 0 2k
.tf v(out) vin
.end
";
    let netlist = Netlist::parse(deck).expect("parse");
    let tf = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Tf {
                output_node,
                reference_node,
                output_is_current,
                input_source,
                sweep: None,
            } => Some((
                output_node.clone(),
                reference_node.clone(),
                *output_is_current,
                input_source.clone(),
            )),
            _ => None,
        })
        .expect(".tf must parse into an analysis command");
    assert_eq!(tf.0.to_uppercase(), "OUT");
    assert_eq!(tf.1, None);
    assert!(!tf.2);
    assert_eq!(tf.3.to_uppercase(), "VIN");

    let differential = "\
* tf differential probe
vin in 0 dc 1
r1 in out 1k
r2 out 0 2k
.tf v(out,in) vin
.end
";
    let netlist = Netlist::parse(differential).expect("parse");
    assert!(netlist.analyses.iter().any(|analysis| matches!(
        analysis,
        AnalysisCommand::Tf { reference_node: Some(reference), .. }
            if reference.eq_ignore_ascii_case("in")
    )));

    let current = "\
* tf current probe
vin in 0 dc 1
r1 in mid 1k
vmeas mid out dc 0
r2 out 0 2k
.tf i(vmeas) vin
.end
";
    let netlist = Netlist::parse(current).expect("parse");
    assert!(netlist.analyses.iter().any(|analysis| matches!(
        analysis,
        AnalysisCommand::Tf { output_node, output_is_current: true, .. }
            if output_node.eq_ignore_ascii_case("vmeas")
    )));
}

#[test]
fn tf_voltage_probe_matches_ngspice_oracle() {
    // ngspice-46: transfer_function = 6.666667e-01,
    // output_impedance_at_v(out) = 6.666667e+02,
    // vin#input_impedance = 3.000000e+03.
    let deck = "\
* tf divider
vin in 0 dc 1
r1 in out 1k
r2 out 0 2k
.tf v(out) vin
.end
";
    let netlist = Netlist::parse(deck).expect("parse");
    let engine = Engine::new(SimulationConfig::default());
    let result = engine
        .run_transfer_function_with_abort(&netlist, "OUT", None, false, "VIN", &NoAbort)
        .expect("tf analysis");
    assert_close(result.gain, 2.0 / 3.0, "transfer function");
    assert_close(result.input_impedance, 3000.0, "input impedance");
    assert_close(result.output_impedance, 2000.0 / 3.0, "output impedance");
}

#[test]
fn tf_current_probe_matches_ngspice_oracle() {
    // ngspice-46: transfer_function = 3.333333e-04,
    // vin#input_impedance = 3.000000e+03,
    // vmeas#output_impedance = 1.000000e+20 (infinite sentinel).
    let deck = "\
* tf transadmittance
vin in 0 dc 1
r1 in mid 1k
vmeas mid out dc 0
r2 out 0 2k
.tf i(vmeas) vin
.end
";
    let netlist = Netlist::parse(deck).expect("parse");
    let engine = Engine::new(SimulationConfig::default());
    let result = engine
        .run_transfer_function_with_abort(&netlist, "VMEAS", None, true, "VIN", &NoAbort)
        .expect("tf analysis");
    assert_close(result.gain, 1.0 / 3000.0, "transadmittance");
    assert_close(result.input_impedance, 3000.0, "input impedance");
    assert_close(
        result.output_impedance,
        1.0e20,
        "current-probe output impedance sentinel",
    );
}

#[test]
fn tf_current_source_input_matches_ngspice_oracle() {
    // ngspice-46: transfer_function = 3.000000e+03,
    // iin#input_impedance = 3.000000e+03,
    // output_impedance_at_v(in) = 3.000000e+03.
    let deck = "\
* tf current input
iin 0 in dc 0
r1 in 0 3k
.tf v(in) iin
.end
";
    let netlist = Netlist::parse(deck).expect("parse");
    let engine = Engine::new(SimulationConfig::default());
    let result = engine
        .run_transfer_function_with_abort(&netlist, "IN", None, false, "IIN", &NoAbort)
        .expect("tf analysis");
    assert_close(result.gain, 3000.0, "transimpedance");
    assert_close(result.input_impedance, 3000.0, "input impedance");
    assert_close(result.output_impedance, 3000.0, "output impedance");
}

#[test]
fn tf_rejects_non_source_inputs() {
    let deck = "\
* tf bad input
vin in 0 dc 1
r1 in out 1k
r2 out 0 2k
.tf v(out) r1
.end
";
    let netlist = Netlist::parse(deck).expect("parse");
    let engine = Engine::new(SimulationConfig::default());
    assert!(
        engine
            .run_transfer_function_with_abort(&netlist, "OUT", None, false, "R1", &NoAbort)
            .is_err(),
        ".tf with a resistor as input source must be rejected"
    );
}

#[test]
fn tf_current_probe_impedance_matches_ngspice_branch_rules() {
    let engine = Engine::new(SimulationConfig::default());
    let passive = Netlist::parse("same-source TF\nVin in 0 0\nR1 in 0 1k\n.end\n").unwrap();
    let result = engine
        .run_transfer_function_with_abort(&passive, "vin", None, true, "VIN", &NoAbort)
        .unwrap();
    // ngspice tfanal.c reuses Zin for a probe of the input voltage source.
    assert_close(result.input_impedance, 1000.0, "input impedance");
    assert_close(
        result.output_impedance,
        1000.0,
        "same-source output impedance",
    );

    let active = Netlist::parse(
        "active branch TF\nVin in 0 0\nRin in 0 1k\n\
        Vprobe out 0 0\nGnegative 0 out out 0 0.001\n.end\n",
    )
    .unwrap();
    let result = engine
        .run_transfer_function_with_abort(&active, "Vprobe", None, true, "Vin", &NoAbort)
        .unwrap();
    // A unit branch drive draws +1 mA from this negative conductance.
    // ngspice returns 1 / max(1e-20, Iprobe), not an unconditional sentinel.
    assert_close(result.output_impedance, 1000.0, "active output impedance");
}

/// The operating point keeps the value of an integral, so its slope does
/// too: whatever is not behind the integral has the gain it has without it.
#[test]
fn tf_and_dc_sensitivity_keep_the_value_of_an_integral() {
    let deck = |source: &str| {
        Netlist::parse(&format!(
            "a divider beside an integral\n\
            V1 a 0 1\nR1 a b 1\nR2 b 0 1\n{source}\nR3 c 0 1k\n.end\n"
        ))
        .unwrap()
    };
    let engine = Engine::new(SimulationConfig::default());
    for (source, output, expected) in [
        ("B1 c 0 V=idt(V(a)-1)", "b", [0.5, 2.0, 0.5]),
        ("B1 c 0 V=3*V(b)+idt(V(a)-1)", "c", [1.5, 2.0, 0.0]),
        ("B1 0 c I=2m*V(b)+idt(V(a)-1)", "c", [1.0, 2.0, 1000.0]),
    ] {
        let result = engine
            .run_transfer_function_with_abort(&deck(source), output, None, false, "v1", &NoAbort)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_close(result.gain, expected[0], source);
        assert_close(result.input_impedance, expected[1], source);
        assert_close(result.output_impedance, expected[2], source);
    }
    let beside = deck("B1 c 0 V=idt(V(a)-1)");
    let slopes = engine.run_sensitivity_linearized(&beside, 2, None).unwrap();
    assert_close(slopes.output_value, 0.5, "V(b)");
    assert_close(slopes.get("R1").unwrap().absolute, -0.25, "dV(b)/dR1");
}

#[test]
fn tf_ground_only_probe_has_zero_response() {
    let netlist = Netlist::parse("ground-only transfer\nIin 0 0 0\n.end\n").unwrap();
    let result = Engine::new(SimulationConfig::default())
        .run_transfer_function_with_abort(&netlist, "0", None, false, "Iin", &NoAbort)
        .unwrap();
    assert_eq!(result.gain, 0.0);
    assert_eq!(result.input_impedance, 0.0);
    assert_eq!(result.output_impedance, 0.0);
}
