//! The swept transfer function (`.TF <output> DEC n f1 f2`, Spectre's `xf`).
//!
//! No oracle tool runs this card, so each curve is checked against the
//! cross-analysis it must equal: an AC run of the same circuit with that one
//! source driven at AC 1 and every other source's AC zero. The circuit has
//! three sources (two voltage, one current) and a diode biased well off zero,
//! so the small-signal matrix is the linearized one, not the bare netlist's.

use num_complex::Complex64;
use rspice_core::NoAbort;
use rspice_core::analysis::TransferSourceQuantity;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::{AnalysisCommand, FreqVariation, Netlist};

/// The circuit with `ac` written on the source it names, every other source
/// carrying no AC drive.
fn deck(driven: Option<&str>) -> String {
    let ac = |name: &str| {
        if driven.is_some_and(|driven| driven.eq_ignore_ascii_case(name)) {
            " AC 1"
        } else {
            ""
        }
    };
    format!(
        "swept transfer function\n\
         VIN in 0 DC 2{}\n\
         R1 in a 1k\n\
         D1 a 0 DMOD\n\
         C1 a b 10n\n\
         R2 b out 2k\n\
         VB c 0 DC 1.5{}\n\
         R3 c out 3k\n\
         L1 out d 1m\n\
         IX d 0 DC 0.5m{}\n\
         RD d 0 1k\n\
         C2 out 0 1n\n\
         .model DMOD D(IS=1e-14 N=1.05 CJO=2p RS=5)\n\
         .end\n",
        ac("VIN"),
        ac("VB"),
        ac("IX"),
    )
}

const FREQUENCIES: [f64; 8] = [1.0, 10.0, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8];

fn assert_phasor_close(actual: Complex64, expected: Complex64, what: &str) {
    let tolerance = 1e-9 * expected.norm() + 1e-15;
    assert!(
        (actual - expected).norm() <= tolerance,
        "{what}: swept transfer {actual}, AC with the source alone {expected}"
    );
}

/// The AC response of `output` with `source` alone driven at AC 1.
fn ac_response(source: &str, output: &str, frequency_index: usize) -> Complex64 {
    let netlist = Netlist::parse(&deck(Some(source))).expect("AC deck parses");
    let results = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &FREQUENCIES)
        .expect("AC solves");
    let point = &results[frequency_index];
    let voltage = |node: &str| {
        point
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .map(|index| point.voltages[index])
            .unwrap_or_else(|| panic!("AC result has no node {node}"))
    };
    match output {
        "V(out)" => voltage("out"),
        "V(out,a)" => voltage("out") - voltage("a"),
        "I(VB)" => point
            .branch_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("VB"))
            .map(|index| point.currents[index])
            .expect("AC result has the VB branch"),
        other => panic!("no AC reading for {other}"),
    }
}

#[test]
fn transfer_observes_the_same_external_lead_as_dc_and_ac() {
    let engine = Engine::default();
    let frequencies = [1., 1e6];
    for observer in ["", "B1 view 0 V=I(L1)\nR2 view 0 1k"] {
        for cp in [0., 1e-8] {
            let deck = Netlist::parse(&format!(
                "external current\n\
                 V1 in 0 1 AC 1\n\
                 R1 in out 10\n\
                 L1 out 0 1m Rser=10 Rpar=10 Cpar={cp:e}\n\
                 {observer}\n\
                 .end\n"
            ))
            .unwrap();
            let op = engine.run_dc_op(&deck).unwrap();
            let dc = engine
                .run_transfer_function_with_abort(&deck, "L1", None, true, "V1", &NoAbort)
                .unwrap();
            let ac = engine.run_ac(&deck, &frequencies).unwrap();
            let swept = engine
                .run_swept_transfer_function_with_abort(
                    &deck,
                    "L1",
                    None,
                    true,
                    &frequencies,
                    &NoAbort,
                )
                .unwrap();
            assert!((op.branch_current_named("L1").unwrap() - 1. / 15.).abs() < 1e-12);
            assert!((dc.gain - 1. / 15.).abs() < 1e-12);
            assert_eq!(swept.sources.len(), 1);
            assert_eq!(swept.sources[0].source, "V1");
            for (i, f) in frequencies.into_iter().enumerate() {
                let jw = Complex64::new(0., std::f64::consts::TAU * f);
                let load: Complex64 = 1. / (10. + jw * 1e-3) + 0.1 + jw * cp;
                let expected = load / (1. + 10. * load);
                let index = ac[i].branch_names.iter().position(|n| n == "L1").unwrap();
                assert_phasor_close(ac[i].currents[index], expected, "AC lead");
                assert_phasor_close(swept.sources[0].transfer[i], expected, "swept lead");
            }
        }
    }
}

#[test]
fn a_saved_transient_keeps_the_unmetered_layout_for_terminal_probes() {
    use rspice_core::engine::{SensitivityCardResult, SmallSignalCardResult, TransientEnd};

    let deck = Netlist::parse(
        "lead at transient bias\n\
         V1 in 0 1 AC 1\n\
         V2.__LEAD aux 0 0\n\
         R1 in out 10\n\
         L1 out 0 1m Rser=10 Rpar=10\n\
         .tran 1u 10u 0 1u\n\
         .tf I(L1) V1\n\
         .sens I(L1) R1 AC LIN 1 1meg 1meg\n\
         .end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let (_, end) = engine
        .run_tran_checkpointed_with_abort(&deck, 5e-6, 1e-6, &NoAbort)
        .unwrap();
    let TransientEnd::Checkpoint(saved) = end else {
        panic!()
    };
    let restored = engine
        .run_small_signal_at_checkpoint(&deck, 1, &saved, &NoAbort)
        .unwrap();
    let SmallSignalCardResult::TransferFunction(dc) = restored.result else {
        panic!()
    };
    assert!((dc.gain - 1. / 15.).abs() < 1e-12);
    assert_eq!(dc.output_impedance, 1e20);
    let states = engine
        .run_small_signal_at_transient_times(&deck, 2, &[5e-6], &NoAbort)
        .unwrap();
    let SmallSignalCardResult::Sensitivity(sens) = &states[0].result else {
        panic!()
    };
    let SensitivityCardResult::Ac(ac) = sens.as_ref() else {
        panic!()
    };
    let y = ac.output_values[0];
    assert!((ac.sensitivities[0].absolute[0] + y * y).norm() < 1e-5 * y.norm_sqr());

    // Authored sources with private-looking names remain independent inputs.
    let swept = engine
        .run_swept_transfer_function_with_abort(&deck, "L1", None, true, &[1e6], &NoAbort)
        .unwrap();
    assert_eq!(swept.sources.len(), 2);
    assert!(swept.sources.iter().any(|s| s.source == "V2.__LEAD"));
}

#[test]
fn swept_transfer_from_every_source_equals_ac_with_that_source_alone() {
    let netlist = Netlist::parse(&deck(None)).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    for (output, node, reference, current) in [
        ("V(out)", "out", None, false),
        ("V(out,a)", "out", Some("a"), false),
        ("I(VB)", "VB", None, true),
    ] {
        let swept = engine
            .run_swept_transfer_function_with_abort(
                &netlist,
                node,
                reference,
                current,
                &FREQUENCIES,
                &NoAbort,
            )
            .expect("swept transfer function solves");
        assert!(
            swept.output.eq_ignore_ascii_case(output),
            "{}",
            swept.output
        );
        let names = swept
            .sources
            .iter()
            .map(|source| source.source.to_ascii_uppercase())
            .collect::<Vec<_>>();
        assert_eq!(names, ["VIN", "VB", "IX"], "every independent source");
        assert_eq!(swept.sources[2].quantity, TransferSourceQuantity::Current);
        for source in &swept.sources {
            assert_eq!(source.transfer.len(), FREQUENCIES.len());
            for (index, value) in source.transfer.iter().enumerate() {
                assert_phasor_close(
                    *value,
                    ac_response(&source.source, output, index),
                    &format!(
                        "{output} from {} at {} Hz",
                        source.source, FREQUENCIES[index]
                    ),
                );
            }
        }
    }
}

#[test]
fn the_swept_card_names_a_band_and_no_source() {
    let netlist = Netlist::parse(&deck(None).replace(".end", ".tf v(out) dec 10 1 1g\n.end"))
        .expect("swept .TF parses");
    let Some(AnalysisCommand::Tf {
        output_node,
        input_source,
        sweep: Some(sweep),
        ..
    }) = netlist.analyses.first()
    else {
        panic!("expected one swept .TF card, got {:?}", netlist.analyses);
    };
    assert!(output_node.eq_ignore_ascii_case("out"));
    assert!(input_source.is_empty());
    assert_eq!(sweep.variation, FreqVariation::Dec);
    assert_eq!(sweep.points, 10);
    assert_eq!((sweep.start_freq, sweep.stop_freq), (1.0, 1e9));

    let fractional = deck(None).replace(".end", ".tf v(out) dec 2.5 1 1g\n.end");
    assert!(
        Netlist::parse(&fractional).is_err(),
        "a fractional point count is refused"
    );
}

#[test]
fn a_swept_transfer_to_a_missing_node_is_refused_by_name() {
    let netlist = Netlist::parse(&deck(None)).expect("deck parses");
    let error = Engine::new(SimulationConfig::default())
        .run_swept_transfer_function_with_abort(
            &netlist,
            "nowhere",
            None,
            false,
            &FREQUENCIES,
            &NoAbort,
        )
        .expect_err("an unknown output node is refused");
    assert!(error.to_string().contains("nowhere"), "{error}");
}

#[test]
fn swept_current_sources_match_authored_unit_ac_on_a_complex_load() {
    let engine = Engine::default();
    for source in [
        "I1 0 out DC 0 AC 1 M=4",
        ".subckt cell out\nI1 0 out DC 0 AC 1 M=2\n.ends\nX1 out cell M=2",
    ] {
        let netlist = Netlist::parse(&format!(
            "unit AC\n{source}\nI2 out 0 0\nR1 out 0 1k\nC1 out 0 1u\n.end\n"
        ))
        .unwrap();
        let ac = engine.run_ac(&netlist, &FREQUENCIES).unwrap();
        let swept = engine
            .run_swept_transfer_function_with_abort(
                &netlist,
                "out",
                None,
                false,
                &FREQUENCIES,
                &NoAbort,
            )
            .unwrap();
        assert_eq!(swept.sources.len(), 2);
        for (i, point) in ac.iter().enumerate() {
            let index = point
                .node_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case("out"))
                .unwrap();
            let z = 1000.0 / Complex64::new(1., std::f64::consts::TAU * 1e-3 * FREQUENCIES[i]);
            assert_phasor_close(point.voltages[index], 4.0 * z, source);
            for curve in &swept.sources {
                let expected = if curve.source == "I2" {
                    -z
                } else {
                    point.voltages[index]
                };
                assert_phasor_close(curve.transfer[i], expected, &curve.source);
            }
        }
    }
}

#[test]
fn swept_transfer_keeps_a_tiny_signal_when_both_ports_ride_on_common_mode() {
    // The two ground legs put 2e18 ohms in parallel with R2. The signal
    // across the output pair is much smaller than one ULP of either node.
    let deck = Netlist::parse(
        "Differential drive\nI1 a b 0 M=2\nI2 b a 0 M=3\n\
         R1 a u .5\nR1b b u .5\nR2 a c 1e18\nR3 b d 1e18\n\
         R4 c w .25\nL4b d w .75\nR5 a 0 1e18\nR6 c 0 1e18\n.end\n",
    )
    .unwrap();
    let frequencies = [1., 4.];
    for (output, reference, current) in [("R4", None, true), ("c", Some("d"), false)] {
        let result = Engine::default()
            .run_swept_transfer_function_with_abort(
                &deck,
                output,
                reference,
                current,
                &frequencies,
                &NoAbort,
            )
            .unwrap();
        for (source, drive) in [("I1", -2.), ("I2", 3.)] {
            let curve = result.sources.iter().find(|s| s.source == source).unwrap();
            for (&actual, f) in curve.transfer.iter().zip(frequencies) {
                let z = Complex64::new(0.25, std::f64::consts::TAU * f * 0.75);
                let i = drive / (1. + 5e18 / 3. + z);
                let expected = if current { i } else { i * z };
                assert!(
                    (actual - expected).norm() <= 1e-10 * expected.norm(),
                    "{source} at {f} Hz, {actual} vs {expected}"
                );
            }
        }
    }
}

#[test]
fn xf_floating_voltage_source_keeps_weak_branch_transfer() {
    let deck = Netlist::parse(
        "Floating source\nV1 a m 0\nR1 m b 1\nR2 a c 1e18\nR3 b d 1e18\n\
         R4 c d 1\nR5 a 0 1e18\nR6 c 0 1e18\n.end\n",
    )
    .unwrap();
    for (p, n, sign) in [("c", "d", 1.), ("d", "c", -1.)] {
        let result = Engine::default()
            .run_swept_transfer_function_with_abort(&deck, p, Some(n), false, &[1.], &NoAbort)
            .unwrap();
        let gain = sign / (2. + 5e18 / 3.);
        assert!((result.sources[0].transfer[0] / gain - 1.).norm() < 1e-10);
    }
}

#[test]
fn swept_current_source_rejects_a_nonfinite_unit_response() {
    let netlist = Netlist::parse("overflow\nI1 0 out 0 M=1e308\nR1 out 0 1k\n.end\n").unwrap();
    let error = Engine::default()
        .run_swept_transfer_function_with_abort(&netlist, "out", None, false, &[1.0], &NoAbort)
        .unwrap_err();
    assert!(error.to_string().contains("I1"), "{error}");
}
