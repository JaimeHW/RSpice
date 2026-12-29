//! End-to-end tests for EXP, SFFM, and AM transient sources.
//!
//! The waveform formulas are transcribed from ngspice-46 vsrcload.c; these
//! tests pin them analytically (a voltage source's node equals the source
//! value exactly at every accepted timepoint) plus the parity quirks: EXP
//! tstep defaults, exact 0 before TD for the modulated sources, degree phases,
//! the MDI clamp, and the DC operating point seeing 0.

use std::f64::consts::PI;

use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::{Netlist, SourceSpec};

const TOL: f64 = 1e-9;

#[test]
fn advanced_source_bias_reaches_ac_and_dc_sweeps_without_replacing_an_authored_dc() {
    // LTspice 26.1.1 and QSPICE64. The AC gain of s²/2 at unit excitation
    // directly measures the bias used in the small-signal linearization.
    for (profile, age, train, pulse) in [
        ("ltspice", 0.25_f64, 1.999_999_999_721_053, 0.0),
        ("qspice", 0.4_f64, 1.864_994_035_178_936, 2.0),
    ] {
        let deck = Netlist::parse(&format!(
            "advanced sources\n.options rspice_dialect={profile}\n\
             .param d=-2m\n.subckt wave p c\n\
             V1 p 0 AC 1 SIN(1 2 1k {{d}} 200 0 1.25)\n\
             V2 c 0 DC 7 AC 1 SIN(1 2 1k {{d}} 200 0 1.25)\n\
             .ends\nX1 s w wave\nB1 b 0 V=V(s)*V(s)/2\nB2 y 0 V=V(w)*V(w)/2\n\
             VX x 0 0\nRX x 0 1k\nIE 0 e EXP(1 2 -.2m 1m 1m 1m)\nRE e 0 1\n\
             VT t 0 EXP(1 2 -2.2m .1m .4m .1m 1m 10)\n\
             VP p 0 PULSE(0 2 -2m 1m 1m 4m 10m)\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let op = engine.run_dc_op(&deck).unwrap();
        let sweep = engine.run_dc_sweep(&deck, "VX", 0., 1., 0.5).unwrap();
        let tran = engine.run_tran(&deck, 2e-6, 1e-7).unwrap();
        let sine = 1.0 + 2.0 * (-age).exp();
        for (node, expected) in [
            ("s", sine),
            ("w", 7.0),
            ("e", 2.0 - (-0.2_f64).exp()),
            ("t", train),
            ("p", pulse),
        ] {
            for result in std::iter::once(&op).chain(sweep.iter().map(|(_, result)| result)) {
                let value = result.try_voltage_named(node).unwrap();
                assert!((value - expected).abs() < 1e-10, "{profile} {node} {value}");
            }
            let initial = tran.try_voltage_waveform_named(node).unwrap()[0];
            let waveform = if node == "w" { sine } else { expected };
            assert!((initial - waveform).abs() < 1e-10);
        }
        let ac = &engine.run_ac(&deck, &[1e3]).unwrap()[0];
        for (node, bias) in [("b", sine), ("y", 7.0)] {
            let index = ac
                .node_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case(node))
                .unwrap();
            assert!((ac.voltages[index].norm() - bias).abs() < 1e-10);
        }
    }
}

#[test]
fn advanced_source_bias_uses_the_authored_qspice_period_before_transient_extension() {
    // QSPICE64 counts and folds PER as written for .op. In .tran these
    // pulses all run with a six-second period. The first PER includes its
    // end, while an expired count has already returned to V1.
    for (advance, period, expected) in [
        (2.0, 0.0, 0.0),
        (2.0, 2.0, 1.0),
        (2.5, 2.0, 0.5),
        (4.0, 2.0, 0.0),
    ] {
        let net = Netlist::parse(&format!(
            "period\n.options rspice_dialect=qspice\n\
             V1 n 0 PULSE(0 1 -{advance} 1 1 4 {period} 2)\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let op = engine.run_dc_op(&net).unwrap();
        assert_eq!(op.try_voltage_named("n"), Some(expected));
        let tr = engine.run_tran(&net, 0.25, 0.1).unwrap();
        assert_eq!(tr.try_voltage_waveform_named("n").unwrap()[0], 1.0);
    }
}

#[test]
fn advanced_source_bias_uses_standalone_defaults_only_in_explicit_profiles() {
    for (profile, card, expected) in [
        ("rspice_dialect=qspice", "PULSE(0 2 -1p 0 0 4m 10m)", 2.0),
        ("rspice_dialect=qspice", "PULSE(0 2 -10m 0 0 4m 10m)", 0.0),
        (
            "rspice_dialect=qspice",
            "EXP(1 2 -0 1m -1m 1m)",
            (-1.0_f64).exp(),
        ),
        (
            "rspice_dialect=ltspice",
            "EXP(1 2 -1p 1p)",
            -(-1.0_f64).exp_m1(),
        ),
        ("rspice_dialect=ltspice", "EXP(1 2 -1p 1p 0 1p 1m)", 1.0),
        ("rspice_dialect=ltspice", "SIN(1 2 -1k -0 200 30 1.25)", 2.0),
        ("rspice_dialect=rspice", "SIN(1 2 1k -.2m 200)", 1.0),
        ("rspice_source=qspice", "PULSE(0 2 -2m 1m 1m 4m 10m)", 0.0),
        ("rspice_source=ltspice", "EXP(1 2 -.2m 1m 1m 1m 10m)", 1.0),
    ] {
        let deck =
            Netlist::parse(&format!("bias\n.options {profile}\nV1 n 0 {card}\n.end")).unwrap();
        let op = Engine::default().run_dc_op(&deck).unwrap();
        let value = op.try_voltage_named("n").unwrap();
        assert!((value - expected).abs() < 1e-12, "{profile} {card} {value}");
    }
}

fn sffm_reference(t: f64, vo: f64, va: f64, fc: f64, mdi: f64, fm: f64, td: f64) -> f64 {
    let tp = t - td;
    if tp <= 0.0 {
        0.0
    } else {
        vo + va * ((2.0 * PI * fc * tp) + mdi * (2.0 * PI * fm * tp).sin()).sin()
    }
}

fn am_reference(t: f64, vo: f64, vmo: f64, vma: f64, fm: f64, fc: f64, td: f64) -> f64 {
    let tp = t - td;
    if tp <= 0.0 {
        0.0
    } else {
        vo + (vmo + vma * (2.0 * PI * fm * tp).sin()) * (2.0 * PI * fc * tp).sin()
    }
}

fn exp_reference(t: f64, v1: f64, v2: f64, td1: f64, tau1: f64, td2: f64, tau2: f64) -> f64 {
    if t <= td1 {
        v1
    } else if t <= td2 {
        v1 + (v2 - v1) * (1.0 - (-(t - td1) / tau1).exp())
    } else {
        v1 + (v2 - v1) * (1.0 - (-(t - td1) / tau1).exp())
            - (v2 - v1) * (1.0 - (-(t - td2) / tau2).exp())
    }
}

fn transient_node_values(
    deck: &str,
    node: &str,
    tstop: f64,
    max_step: f64,
) -> (Vec<f64>, Vec<f64>) {
    transient_node_values_with_config(deck, node, tstop, max_step, SimulationConfig::default())
}

fn transient_node_values_with_config(
    deck: &str,
    node: &str,
    tstop: f64,
    max_step: f64,
    config: SimulationConfig,
) -> (Vec<f64>, Vec<f64>) {
    let netlist = Netlist::parse(deck).expect("parse");
    let engine = Engine::new(config);
    let result = engine
        .run_tran(&netlist, tstop, max_step)
        .expect("transient");
    let idx = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} missing from {:?}", result.node_names));
    (result.time.clone(), result.voltages[idx].clone())
}

#[test]
fn exp_parses_full_and_short_forms() {
    let deck = "\
* exp parse
v1 1 0 exp(0.1 1.2 2n 0.5n 5n 1n)
r1 1 0 1k
.end
";
    let netlist = Netlist::parse(deck).expect("parse");
    let Some(rspice_core::netlist::ElementKind::VoltageSource(SourceSpec::Exp {
        v1,
        v2,
        td1,
        tau1,
        td2,
        tau2,
        timing_rule: rspice_core::netlist::ExpTimingRule::Dialect,
    })) = netlist
        .elements
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case("v1"))
        .map(|e| &e.kind)
    else {
        panic!("expected EXP source");
    };
    assert_eq!(*v1, 0.1);
    assert_eq!(*v2, 1.2);
    assert_eq!(*td1, 2.0e-9);
    assert_eq!(*tau1, 0.5e-9);
    assert_eq!(*td2, 5.0e-9);
    assert_eq!(*tau2, 1.0e-9);

    let short = "\
* exp short
v1 1 0 exp(0 1)
r1 1 0 1k
.end
";
    let netlist = Netlist::parse(short).expect("parse");
    let Some(rspice_core::netlist::ElementKind::VoltageSource(SourceSpec::Exp {
        td1,
        tau1,
        td2,
        tau2,
        ..
    })) = netlist
        .elements
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case("v1"))
        .map(|e| &e.kind)
    else {
        panic!("expected EXP source");
    };
    assert!(
        td1.is_nan() && tau1.is_nan() && td2.is_nan() && tau2.is_nan(),
        "omitted EXP timing values must stay NaN for tstep-based defaults"
    );
}

#[test]
fn exp_transient_matches_ngspice_formula_and_breakpoints() {
    let deck = "\
* exp waveform
v1 1 0 exp(0.1 1.2 2n 0.5n 5n 1n)
r1 1 0 1k
.tran 0.1n 8n
.end
";
    let (times, values) = transient_node_values(deck, "1", 8.0e-9, 0.1e-9);
    assert!(times.len() > 20, "expected a dense transient");
    for (t, v) in times.iter().zip(values.iter()) {
        let expected = exp_reference(*t, 0.1, 1.2, 2.0e-9, 0.5e-9, 5.0e-9, 1.0e-9);
        assert!(
            (v - expected).abs() < TOL,
            "exp at t={t}: got {v}, formula {expected}"
        );
    }
    assert!(
        times.iter().any(|t| (t - 2.0e-9).abs() < 1e-15)
            && times.iter().any(|t| (t - 5.0e-9).abs() < 1e-15),
        "TD1 and TD2 must be breakpoint timepoints"
    );
}

const EXP_DEFAULT_TIMING: &str = "\
* exp default timing
v1 1 0 exp(0 1)
r1 1 0 1k
.tran 1n 4n
.end
";

/// `EXP(0 1)` under the ngspice dialect takes the ngspice manual's defaults
/// (section 4.1.3): TD1 = 0, TAU1 = TAU2 = TSTEP, TD2 = TD1 + TSTEP.
/// ngspice-47 delays the rise by TSTEP, against its manual.
#[test]
fn exp_omitted_timing_uses_the_ngspice_manual_defaults_end_to_end() {
    let (times, values) = transient_node_values_with_config(
        EXP_DEFAULT_TIMING,
        "1",
        4.0e-9,
        1.0e-9,
        SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice),
    );
    for (t, v) in times.iter().zip(values.iter()) {
        let expected = exp_reference(*t, 0.0, 1.0, 0.0, 1.0e-9, 1.0e-9, 1.0e-9);
        assert!(
            (v - expected).abs() < TOL,
            "defaulted exp at t={t}: got {v}, formula {expected}"
        );
    }
    assert!(
        times.iter().any(|t| (t - 1.0e-9).abs() < 1e-15),
        "the defaulted TD2 must be a breakpoint timepoint"
    );
}

/// `EXP(0 1)` under RSpice's own rules: QSPICE refuses an EXP without TD1
/// and TAU1, so they take LTspice 26's 0, an ideal rise at 0 s, and QSPICE
/// never falls when TD2 and TAU2 are left out. The card steps to V2 and holds.
#[test]
fn exp_omitted_timing_steps_and_holds_under_rspices_rules_end_to_end() {
    let (times, values) = transient_node_values(EXP_DEFAULT_TIMING, "1", 4.0e-9, 1.0e-9);
    assert!(times.len() > 3, "expected a transient");
    for (t, v) in times.iter().zip(values.iter()) {
        let expected = if *t > 0.0 { 1.0 } else { 0.0 };
        assert!(
            (v - expected).abs() < TOL,
            "defaulted exp at t={t}: got {v}, expected {expected}"
        );
    }
}

#[test]
fn sffm_parses_full_and_short_forms() {
    let deck = "\
* sffm parse
v1 1 0 sffm(0.2 1 1meg 5 100k 2u 30 60)
r1 1 0 1k
.end
";
    let netlist = Netlist::parse(deck).expect("parse");
    let Some(rspice_core::netlist::ElementKind::VoltageSource(SourceSpec::Sffm {
        offset,
        amplitude,
        carrier_freq,
        modulation_index,
        signal_freq,
        delay,
        phase_modulation,
        phase_carrier,
    })) = netlist
        .elements
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case("v1"))
        .map(|e| &e.kind)
    else {
        panic!("expected SFFM source");
    };
    assert_eq!(*offset, 0.2);
    assert_eq!(*amplitude, 1.0);
    assert_eq!(*carrier_freq, 1.0e6);
    assert_eq!(*modulation_index, 5.0);
    assert_eq!(*signal_freq, 1.0e5);
    assert_eq!(*delay, 2.0e-6);
    assert_eq!(*phase_modulation, 30.0);
    assert_eq!(*phase_carrier, 60.0);

    let short = "\
* sffm short
v1 1 0 sffm(0 1)
r1 1 0 1k
.end
";
    let netlist = Netlist::parse(short).expect("parse");
    let Some(rspice_core::netlist::ElementKind::VoltageSource(SourceSpec::Sffm {
        carrier_freq,
        signal_freq,
        ..
    })) = netlist
        .elements
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case("v1"))
        .map(|e| &e.kind)
    else {
        panic!("expected SFFM source");
    };
    assert!(
        carrier_freq.is_nan() && signal_freq.is_nan(),
        "omitted frequencies must stay NaN for tstop-based defaults"
    );
}

#[test]
fn sffm_transient_matches_ngspice_formula() {
    // 5 us window of SFFM(0.2 1 1meg 5 100k): fc=1 MHz carrier, 100 kHz
    // modulation, MDI=5 (below FC/FM=10 so no clamp).
    let deck = "\
* sffm waveform
v1 1 0 sffm(0.2 1 1meg 5 100k)
r1 1 0 1k
.tran 10n 5u
.end
";
    let (times, values) = transient_node_values_with_config(
        deck,
        "1",
        5.0e-6,
        10.0e-9,
        SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice),
    );
    assert!(times.len() > 100, "expected a dense transient");
    for (t, v) in times.iter().zip(values.iter()) {
        let expected = sffm_reference(*t, 0.2, 1.0, 1.0e6, 5.0, 1.0e5, 0.0);
        assert!(
            (v - expected).abs() < TOL,
            "sffm at t={t}: got {v}, formula {expected}"
        );
    }
}

#[test]
fn sffm_clamps_modulation_index_like_ngspice() {
    // MDI=25 exceeds FC/FM=10, so the ngspice dialect clamps it to 10.
    let deck = "\
* sffm clamp
v1 1 0 sffm(0 1 1meg 25 100k)
r1 1 0 1k
.tran 10n 2u
.end
";
    let (times, values) = transient_node_values_with_config(
        deck,
        "1",
        2.0e-6,
        10.0e-9,
        SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice),
    );
    for (t, v) in times.iter().zip(values.iter()) {
        let expected = sffm_reference(*t, 0.0, 1.0, 1.0e6, 10.0, 1.0e5, 0.0);
        assert!(
            (v - expected).abs() < TOL,
            "clamped sffm at t={t}: got {v}, formula {expected}"
        );
    }
}

#[test]
fn sffm_negative_signal_frequency_completes_and_limits_mdi_to_the_ratio() {
    // FS < 0 is accepted by ngspice: FC/FM = -10 is negative and the MDI
    // limiter is an if/else-if chain, so MDI=5 lands on FC/FM itself
    // (verified against ngspice-46 ngspice_con). This deck used to abort the
    // whole run with a `f64::clamp` min > max panic.
    let deck = "\
* sffm negative fs
v1 1 0 sffm(0 1 1meg 5 -100k)
r1 1 0 1k
.tran 10n 2u
.end
";
    let (times, values) = transient_node_values_with_config(
        deck,
        "1",
        2.0e-6,
        10.0e-9,
        SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice),
    );
    assert!(times.len() > 100, "expected a dense transient");
    for (t, v) in times.iter().zip(values.iter()) {
        let expected = sffm_reference(*t, 0.0, 1.0, 1.0e6, -10.0, -1.0e5, 0.0);
        assert!(
            (v - expected).abs() < TOL,
            "sffm with fs<0 at t={t}: got {v}, formula {expected}"
        );
    }
}

#[test]
fn sffm_is_exactly_zero_before_delay_with_breakpoint() {
    let deck = "\
* sffm delay gating
v1 1 0 sffm(0.5 1 1meg 2 100k 1u)
r1 1 0 1k
.tran 5n 3u
.end
";
    let (times, values) = transient_node_values_with_config(
        deck,
        "1",
        3.0e-6,
        5.0e-9,
        SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice),
    );
    let mut saw_pre_delay = false;
    let mut saw_post_delay = false;
    for (t, v) in times.iter().zip(values.iter()) {
        if *t < 1.0e-6 - 1e-15 {
            saw_pre_delay = true;
            assert_eq!(*v, 0.0, "ngspice SFFM is exactly 0 before TD (t={t})");
        }
        if *t > 1.0e-6 {
            saw_post_delay = true;
            let expected = sffm_reference(*t, 0.5, 1.0, 1.0e6, 2.0, 1.0e5, 1.0e-6);
            assert!(
                (v - expected).abs() < TOL,
                "sffm after delay at t={t}: got {v}, formula {expected}"
            );
        }
    }
    assert!(saw_pre_delay && saw_post_delay);
    assert!(
        times.iter().any(|t| (t - 1.0e-6).abs() < 1e-12),
        "TD must be a breakpoint timepoint"
    );
}

/// The default dialect reads SFFM as QSPICE does: an omitted MDI is no
/// modulation, an omitted or zero FC or FS is one cycle over the stop time,
/// and an authored MDI or a negative frequency stands as written, with no
/// limit at FC/FS. QSPICE at 100 ns, in node order: 0 (a zero crossing of
/// the bare 10 MHz carrier), 0.153894, 0.309017, -0.412915, 0.153894,
/// 0.57127, 0.309214 and -0.28968.
#[test]
fn sffm_defaults_follow_qspice() {
    let deck = "\
* sffm defaults
v1 n1 0 sffm(0 1 10meg)
r1 n1 0 1k
v2 n2 0 sffm(0 1 10meg 0.5)
r2 n2 0 1k
v3 n3 0 sffm(0 1)
r3 n3 0 1k
v4 n4 0 sffm(0 1 1meg 5 1meg)
r4 n4 0 1k
v5 n5 0 sffm(0 1 10meg 0.5 0)
r5 n5 0 1k
v6 n6 0 sffm(0 1 0 0.5 1meg)
r6 n6 0 1k
v7 n7 0 sffm(0 1 1meg 5 -100k)
r7 n7 0 1k
v8 n8 0 sffm(0 1 10meg -0.5 1meg)
r8 n8 0 1k
.end
";
    let one_cycle = 1.0 / 2.0e-6;
    let expected = [
        ("n1", 10.0e6, 0.0, 0.0),
        ("n2", 10.0e6, 0.5, one_cycle),
        ("n3", one_cycle, 0.0, one_cycle),
        ("n4", 1.0e6, 5.0, 1.0e6),
        ("n5", 10.0e6, 0.5, one_cycle),
        ("n6", one_cycle, 0.5, 1.0e6),
        ("n7", 1.0e6, 5.0, -1.0e5),
        ("n8", 10.0e6, -0.5, 1.0e6),
    ];
    let netlist = Netlist::parse(deck).expect("parse");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 2.0e-6, 1.0e-9)
        .expect("transient");
    for (node, fc, mdi, fs) in expected {
        let values = result
            .try_voltage_waveform_named(node)
            .unwrap_or_else(|| panic!("node {node} missing"));
        for (t, v) in result.time.iter().zip(values) {
            let expected = sffm_reference(*t, 0.0, 1.0, fc, mdi, fs, 0.0);
            assert!(
                (v - expected).abs() < TOL,
                "{node} at t={t}: got {v}, formula {expected}"
            );
        }
    }
}

/// QSPICE, LTspice and Xyce read five SFFM values: the output is VO at t = 0
/// and in the operating point, and a sixth to eighth value (ngspice's TD,
/// PHASEM and PHASEC) moves nothing. QSPICE gives every node below 1 at
/// t = 0, 1.47571 at 250 ns and 0.710291 at 500 ns; ngspice gives 0 at t = 0
/// and holds 0 through TD.
#[test]
fn sffm_default_dialect_reads_five_values_from_vo() {
    let deck = "\
* sffm extra values
v1 n1 0 sffm(1 0.5 1meg 2 100k)
r1 n1 0 1k
v2 n2 0 sffm(1 0.5 1meg 2 100k 1u)
r2 n2 0 1k
v3 n3 0 sffm(1 0.5 1meg 2 100k 1u 30)
r3 n3 0 1k
v4 n4 0 sffm(1 0.5 1meg 2 100k 0 30 60)
r4 n4 0 1k
.end
";
    let netlist = Netlist::parse(deck).expect("parse");
    let engine = Engine::new(SimulationConfig::default());
    let op = engine.run_dc_op(&netlist).expect("operating point");
    let result = engine
        .run_tran(&netlist, 3.0e-6, 2.0e-9)
        .expect("transient");
    for node in ["n1", "n2", "n3", "n4"] {
        assert_eq!(
            op.try_voltage_named(node),
            Some(1.0),
            "{node} at the operating point"
        );
        let values = result
            .try_voltage_waveform_named(node)
            .unwrap_or_else(|| panic!("node {node} missing"));
        assert_eq!(values.first().copied(), Some(1.0), "{node} at t = 0");
        for (t, v) in result.time.iter().zip(values) {
            let expected =
                1.0 + 0.5 * (2.0 * PI * 1.0e6 * t + 2.0 * (2.0 * PI * 1.0e5 * t).sin()).sin();
            assert!(
                (v - expected).abs() < TOL,
                "{node} at t={t}: got {v}, formula {expected}"
            );
        }
    }
}

#[test]
fn sffm_xyce_dialect_matches_xyce_five_parameter_formula() {
    let deck = "\
* xyce sffm waveform
v1 1 0 sffm(-0.5 2 100meg 0.3 2.1meg)
r1 1 0 1k
.tran 0.1n 1n
.end
";
    let (times, values) = transient_node_values_with_config(
        deck,
        "1",
        1.0e-9,
        0.1e-9,
        SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce),
    );
    assert_eq!(values.first().copied(), Some(-0.5));
    for (t, v) in times.iter().zip(values.iter()) {
        let expected =
            -0.5 + 2.0 * (2.0 * PI * 100.0e6 * t + 0.3 * (2.0 * PI * 2.1e6 * t).sin()).sin();
        assert!(
            (v - expected).abs() < TOL,
            "xyce sffm at t={t}: got {v}, formula {expected}"
        );
    }
}

#[test]
fn am_transient_matches_ngspice_formula_including_phases() {
    // AM(0.1 0.5 2 20k 1meg 0 45 90): both phase arguments in degrees.
    let deck = "\
* am waveform
v1 1 0 am(0.1 0.5 2 20k 1meg 0 45 90)
r1 1 0 1k
.tran 10n 5u
.end
";
    let (times, values) = transient_node_values(deck, "1", 5.0e-6, 10.0e-9);
    for (t, v) in times.iter().zip(values.iter()) {
        let expected = if *t <= 0.0 {
            0.0
        } else {
            0.1 + (0.5 + 2.0 * (2.0 * PI * 2.0e4 * t + 45.0_f64.to_radians()).sin())
                * (2.0 * PI * 1.0e6 * t + 90.0_f64.to_radians()).sin()
        };
        assert!(
            (v - expected).abs() < TOL,
            "am at t={t}: got {v}, formula {expected}"
        );
    }
}

#[test]
fn am_delay_gates_to_exact_zero() {
    let deck = "\
* am delay gating
v1 1 0 am(0 1 1 50k 1meg 2u)
r1 1 0 1k
.tran 10n 6u
.end
";
    let (times, values) = transient_node_values(deck, "1", 6.0e-6, 10.0e-9);
    for (t, v) in times.iter().zip(values.iter()) {
        if *t < 2.0e-6 - 1e-15 {
            assert_eq!(*v, 0.0, "ngspice AM is exactly 0 before TD (t={t})");
        } else if *t > 2.0e-6 {
            let expected = am_reference(*t, 0.0, 1.0, 1.0, 5.0e4, 1.0e6, 2.0e-6);
            assert!(
                (v - expected).abs() < TOL,
                "am after delay at t={t}: got {v}, formula {expected}"
            );
        }
    }
}

#[test]
fn ngspice_modulated_sources_contribute_zero_to_the_operating_point() {
    // ngspice's vsrcload.c yields exactly 0 at t<=TD, which is what the DC
    // operating point evaluates.
    let deck = "\
* op sees zero
v1 1 0 sffm(0.7 1 1meg 5 100k)
r1 1 2 1k
r2 2 0 1k
v2 3 0 am(0.3 1 1 10k 1meg)
r3 3 0 1k
.op
.end
";
    let netlist = Netlist::parse(deck).expect("parse");
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice));
    let op = engine.run_dc_op(&netlist).expect("op");
    for node in ["1", "2", "3"] {
        let idx = op
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .unwrap_or_else(|| panic!("node {node} missing"));
        assert!(
            op.node_voltages[idx].abs() < 1e-12,
            "OP voltage at node {node} must be 0, got {}",
            op.node_voltages[idx]
        );
    }
}
