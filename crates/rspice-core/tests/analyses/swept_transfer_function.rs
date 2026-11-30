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
