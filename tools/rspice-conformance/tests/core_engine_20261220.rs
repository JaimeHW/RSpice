//! R01–R52 through the public engine, independently of the CLI replay.
use rspice_core::analysis::evaluate_tran_measurements;
use rspice_core::analysis::transient::{TransientResult, resolve_dialect_transient_maximum_step};
use rspice_core::engine::SensitivityCardResult;
use rspice_core::netlist::AnalysisCommand;
use rspice_core::{Complex64, Engine, Netlist, NoAbort, SpiceDialect};
use std::collections::HashMap;

const CASES: &str = include_str!("../testdata/core-engine-20261220/cases.tsv");
const FILES: &str = include_str!("../testdata/core-engine-20261220/fixtures.txt");

fn run_case(case: &str, check: fn(&Netlist, &str)) {
    let name = CASES
        .lines()
        .skip(1)
        .find_map(|row| {
            let (id, rest) = row.split_once('\t')?;
            id.eq_ignore_ascii_case(case)
                .then(|| rest.split_once('\t').unwrap().1)
        })
        .expect("case in manifest");
    let root = tempfile::tempdir().unwrap();
    let hdl = name.replace(".cir", ".vams");
    for file in FILES.split("@@ ").skip(1) {
        let (path, body) = file.split_once('\n').unwrap();
        let path = path.trim_end();
        if path == name || path == hdl {
            std::fs::write(root.path().join(path), body).unwrap();
        }
    }
    let deck = Netlist::parse_file(&root.path().join(name)).unwrap();
    check(&deck, name);
}

// One test per deck so a failing trajectory cannot suppress a control.
macro_rules! cases {
    ($($check:ident => $($case:ident)+;)+) => {
        $($(
            #[test]
            fn $case() { run_case(stringify!($case), $check); }
        )+)+
        #[test]
        fn complete_manifest() {
            let listed: Vec<_> = CASES.lines().skip(1)
                .map(|line| line.split_once('\t').unwrap().0.to_ascii_lowercase()).collect();
            assert_eq!(listed, (1..=52).map(|i| format!("r{i:02}")).collect::<Vec<_>>());
            assert_eq!(listed, [$($(stringify!($case),)+)+]);
        }
    }
}

cases! {
    discharge => r01 r02 r03 r04 r05;
    pulse => r06 r07;
    delay => r08 r09 r10 r11 r12 r13 r14 r15 r16 r17 r18 r19 r20 r21 r22 r23;
    weak_load => r24 r25 r26;
    divider => r27 r28 r29 r30 r31 r32 r33;
    noise => r34 r35 r36;
    sensitivity => r37 r38 r39 r40;
    transfer => r41 r42 r43 r44;
    ac_resistance => r45 r46;
    noise => r47 r48;
    tank => r49 r50;
    residual => r51 r52;
}

#[track_caller]
fn close(actual: f64, wanted: f64, rel: f64, abs: f64) {
    assert!(
        actual.is_finite() && (actual - wanted).abs() <= abs.max(rel * wanted.abs()),
        "got {actual:e}, expected {wanted:e}"
    );
}

#[track_caller]
fn phasor(actual: Complex64, wanted: Complex64) {
    close(
        (actual - wanted).norm(),
        0.,
        0.,
        (1e-5 * wanted.norm()).max(1e-14),
    );
}

fn transient(deck: &Netlist) -> TransientResult {
    let [
        AnalysisCommand::Tran {
            step,
            stop,
            start,
            max_step,
            uic: false,
        },
    ] = deck.analyses.as_slice()
    else {
        panic!("expected one .tran")
    };
    let ceiling = resolve_dialect_transient_maximum_step(
        SpiceDialect::BestAvailable,
        *step,
        *stop,
        *start,
        *max_step,
    )
    .unwrap();
    let result = Engine::default().run_tran(deck, *stop, ceiling).unwrap();
    assert_eq!(result.time[0], 0.);
    assert!(result.time.windows(2).all(|pair| pair[1] > pair[0]));
    close(*result.time.last().unwrap(), *stop, 1e-12, 1e-21);
    result
}

fn measured(deck: &Netlist, result: &TransientResult) -> HashMap<String, f64> {
    let measurements = evaluate_tran_measurements(deck, result);
    assert_eq!(measurements.len(), 4);
    measurements
        .into_iter()
        .map(|m| {
            assert!(m.passed, "{} {:?}", m.name, m.error);
            (m.name, m.value.unwrap())
        })
        .collect()
}

fn discharge(deck: &Netlist, _: &str) {
    let result = transient(deck);
    let voltage = result.try_voltage_waveform_named("a").unwrap();
    close(voltage[0], 1., 1e-5, 1e-14);
    close(voltage[1], (-result.time[1] / 1e-9).exp(), 0.02, 1e-6);
    let m = measured(deck, &result);
    for (name, expected) in [
        ("FIRST", (-1.0_f64).exp()),
        ("CHARGE", 1e-12),
        ("DIS", -1e-12),
        ("POWER", 5e-13),
    ] {
        close(m[name], expected, 0.02, 1e-20);
    }
}

fn pulse(deck: &Netlist, name: &str) {
    let result = transient(deck);
    let (source, sign) = if name == "pulseR.cir" {
        ("I1", 1.)
    } else {
        ("V1", -1.)
    };
    let load = result.try_branch_current_waveform_named("R1").unwrap();
    let drive = result.try_branch_current_waveform_named(source).unwrap();
    assert_eq!(load.len(), result.time.len());
    assert_eq!(drive.len(), load.len());
    for (a, b) in drive.iter().zip(load) {
        close(sign * a - b, 0., 0., 1e-10);
    }
    for edge in [1e-9, 1.001e-9] {
        assert!(result.time.iter().any(|t| (t - edge).abs() < 1e-18));
    }
    let m = measured(deck, &result);
    close(m["MAXV"], 1., 1e-5, 1e-14);
    close(m["CHECK"], 0., 0., 1e-10);
    close(m["SRC"], sign * 1e-15, 0.05, 1e-20);
    close(m["INCR"], 1e-15, 0.05, 1e-20);
}

fn delay(deck: &Netlist, _: &str) {
    let result = transient(deck);
    let input = result.try_voltage_waveform_named("Z").unwrap();
    assert!(input.iter().all(|v| v.is_finite()));
    close(input.iter().copied().fold(0., f64::max), 1., 1e-5, 1e-14);
    let output = result.try_voltage_waveform_named("Y").unwrap();
    assert_eq!(output.len(), result.time.len());
    close(*output.last().unwrap(), 0.01, 0.05, 1e-14);
}

fn weak_load(deck: &Netlist, _: &str) {
    let op = Engine::default().run_dc_op(deck).unwrap();
    close(op.branch_current_named("V1").unwrap(), -1e-9, 1e-5, 1e-12);
    close(
        op.try_dc_observable_named("I(R2)").unwrap(),
        1e-9,
        1e-5,
        1e-12,
    );
}

fn ac(deck: &Netlist, frequencies: &[f64], name: &str, expected: f64) {
    let results = Engine::default().run_ac(deck, frequencies).unwrap();
    assert_eq!(results.len(), frequencies.len());
    for (p, f) in results.iter().zip(frequencies) {
        assert_eq!(p.frequency, *f);
        let node = p
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(name))
            .unwrap();
        phasor(p.voltages[node], expected.into());
    }
}

fn divider(deck: &Netlist, name: &str) {
    let op = Engine::default().run_dc_op(deck).unwrap();
    for node in ["a", "b"] {
        close(op.try_voltage_named(node).unwrap(), 6., 1e-5, 1e-14);
    }
    if name.starts_with("sw1u") {
        close(op.branch_current_named("V1").unwrap(), -6e-10, 1e-5, 1e-12);
    }
    if matches!(name, "resistor.cir" | "switch.cir") {
        ac(deck, &[1000.], "b", 0.5);
    }
}

fn noise(deck: &Netlist, name: &str) {
    let input = if name.starts_with("bcc") { "V1" } else { "I1" };
    let expected = if name == "bccnoise-kcl.cir" {
        0.
    } else {
        (4. * 1.380649e-23_f64 * 300.15 * 1000.).sqrt()
    };
    let points = Engine::default()
        .run_noise_named_with_input_source_and_abort(
            deck,
            "out",
            None,
            input,
            &[1., 2.],
            300.15,
            &NoAbort,
        )
        .unwrap();
    assert_eq!(points.len(), 2);
    for (p, f) in points.iter().zip([1., 2.]) {
        assert_eq!(p.frequency, f);
        close(p.output_noise_rms(), expected, 1e-4, 1e-16);
    }
}

// One volt drives R1 in series with a parallel combination of Rpar and
// Rser + j omega L. The external lead current is the entire source current.
fn admittance(frequency: f64) -> Complex64 {
    let z = Complex64::new(10., std::f64::consts::TAU * frequency * 1e-3);
    1. / (10. + 10. * z / (10. + z))
}

fn sensitivity(deck: &Netlist, name: &str) {
    let result = Engine::default()
        .run_sensitivity_from_card_with_abort(deck, &deck.analyses[0], &NoAbort)
        .unwrap();
    match result {
        SensitivityCardResult::Dc(r) => {
            assert!(!name.starts_with("lead-sensac"));
            assert_eq!(r.output_unit.symbol(), "A");
            assert_eq!(r.sensitivities.len(), 1);
            assert_eq!(r.sensitivities[0].vector_name, "R1");
            close(r.output_value, 1. / 15., 1e-5, 1e-14);
            close(r.sensitivities[0].absolute, -1. / 225., 1e-5, 1e-14);
        }
        SensitivityCardResult::Ac(r) => {
            assert!(name.starts_with("lead-sensac"));
            assert_eq!(r.output_unit.symbol(), "A");
            assert_eq!(r.frequencies, [1., 1e6]);
            assert_eq!(r.sensitivities.len(), 1);
            let s = &r.sensitivities[0];
            assert_eq!(s.vector_name, "R1");
            for (i, f) in r.frequencies.iter().enumerate() {
                let y = admittance(*f);
                phasor(r.output_values[i], y);
                phasor(s.absolute[i], -y * y);
                close(
                    s.magnitude[i].value().unwrap(),
                    -y.norm() * y.re,
                    1e-5,
                    1e-14,
                );
            }
        }
    }
}

fn transfer(deck: &Netlist, name: &str) {
    let engine = Engine::default();
    if name.starts_with("lead-tf") {
        let r = engine
            .run_transfer_function_with_abort(deck, "L1", None, true, "V1", &NoAbort)
            .unwrap();
        assert_eq!(r.gain_unit.symbol(), "S");
        close(r.gain, 1. / 15., 1e-5, 1e-14);
    } else {
        let r = engine
            .run_swept_transfer_function_with_abort(deck, "L1", None, true, &[1., 1e6], &NoAbort)
            .unwrap();
        assert_eq!(r.frequencies, [1., 1e6]);
        assert_eq!(
            r.sources.len(),
            1,
            "private probe sources must stay internal"
        );
        let source = &r.sources[0];
        assert_eq!(source.source, "V1");
        assert_eq!(source.unit(r.output_is_current).symbol(), "S");
        for (i, f) in r.frequencies.iter().enumerate() {
            phasor(source.transfer[i], admittance(*f));
        }
    }
}

fn ac_resistance(deck: &Netlist, _: &str) {
    ac(deck, &[1., 2.], "out", 100.);
}

fn tank(deck: &Netlist, _: &str) {
    let result = transient(deck);
    for node in ["a", "x"] {
        close(
            result.try_voltage_waveform_named(node).unwrap()[0],
            -1.,
            1e-5,
            1e-14,
        );
    }
    close(
        result.try_branch_current_waveform_named("L1").unwrap()[0],
        0.001,
        1e-5,
        1e-14,
    );
}

fn residual(deck: &Netlist, _: &str) {
    let op = Engine::default().run_dc_op(deck).unwrap();
    close(op.try_voltage_named("out").unwrap(), 0.5, 1e-5, 1e-14);
}
