//! Proposed public-API regressions. Kept outside Cargo's test discovery.
//! The tests assert the intended behavior, so failures reproduce the audit.
use rspice_core::analysis::evaluate_tran_measurements;
use rspice_core::analysis::transient::resolve_dialect_transient_maximum_step;
use rspice_core::netlist::DcSweepSpec;
use rspice_core::{Engine, Netlist, NoAbort, SpiceDialect};

fn deck(body: &str) -> Netlist {
    Netlist::parse(&format!("* core regression\n{body}\n.end\n")).unwrap()
}

#[track_caller]
fn near(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "actual {actual:e}, expected {expected:e}, tolerance {tolerance:e}"
    );
}

#[test]
fn adjusted_island_preserves_kcl() {
    let n = deck("V1 i 0 1\nR1 i a 1\nC1 a out 1n\nC2 out 0 1n\nG1 a 0 out 0 1\n.op");
    let op = Engine::default().run_dc_op(&n).unwrap();
    near(
        1. - op.try_voltage_named("a").unwrap() - op.try_voltage_named("out").unwrap(),
        0.,
        1e-9,
    );
}

#[test]
fn sweep_uses_the_operating_point_charge_policy() {
    let n = deck("V1 a 0 1\nC1 a out 1n\nC2 out 0 1n\n.dc V1 1 2 1");
    let points = Engine::default()
        .run_dc_sweep2_spec_with_report_and_abort(
            &n,
            "V1",
            &DcSweepSpec::linear(1., 2., 1.),
            None,
            &NoAbort,
        )
        .unwrap();
    assert_eq!(points.len(), 2);
    for p in points {
        near(
            p.result.try_voltage_named("out").unwrap(),
            p.sweep_value / 2.,
            1e-7,
        );
    }
}

fn auto_step() -> f64 {
    resolve_dialect_transient_maximum_step(SpiceDialect::BestAvailable, 0., 1e-3, None, None)
        .unwrap()
}

#[test]
fn double_exponential_deposits_charge() {
    let n = deck("I1 0 a EXP(0 1m 100u 0.1n 100u 1.1n)\nC1 a 0 1p\nR1 a 0 100G\n.tran 0 1m");
    let t = Engine::default().run_tran(&n, 1e-3, auto_step()).unwrap();
    near(*t.time.last().unwrap(), 1e-3, 1e-15);
    near(
        *t.try_voltage_waveform_named("a").unwrap().last().unwrap(),
        0.9910403906653684,
        0.005,
    );
}

fn mean(source: &str) -> f64 {
    let n = deck(&format!(
        "V1 a 0 {source}\nR1 a 0 1k\n.tran 0 1m\n.meas tran av AVG v(a)"
    ));
    let t = Engine::default().run_tran(&n, 1e-3, auto_step()).unwrap();
    evaluate_tran_measurements(&n, &t)[0].value.unwrap()
}

#[test]
fn complete_sine_cycles_have_zero_mean() {
    near(mean("SIN(0 1 1.024Meg)"), 0., 0.003);
}

#[test]
fn complete_am_cycles_have_zero_mean() {
    near(mean("AM(0 1 0.5 1k 1.024Meg)"), 0., 0.003);
}

#[test]
fn resistor_multiplicity_includes_series_loss() {
    let n = deck("V1 a 0 1\nR1 a 0 1k Rser=1k M=3\n.op");
    let op = Engine::default().run_dc_op(&n).unwrap();
    near(op.branch_current_named("V1").unwrap(), -1.5e-3, 1e-10);
}

fn output_noise(body: &str) -> f64 {
    let n = deck(&format!("{body}\n.noise v(out) V1 lin 2 1 1k"));
    Engine::default()
        .run_noise_named_with_input_source_and_abort(
            &n,
            "out",
            None,
            "V1",
            &[1., 1000.],
            300.15,
            &NoAbort,
        )
        .unwrap()[0]
        .output_noise_rms()
}

#[test]
fn selected_bin_is_noiseless() {
    near(
        output_noise(
            "V1 s 0 2 AC 1\nVG g 0 2\nRsrc s out 15 noiseless\nM1 out g 0 0 dm w=20u l=1u\n.model dm.1 nmos(level=14 vth0=1 lmin=.5u lmax=1.5u wmin=1u wmax=25u noiseless)",
        ),
        0.,
        1e-20,
    );
}

#[test]
fn helper_obeys_the_resolved_noise_flag() {
    near(
        output_noise(
            "V1 a 0 0 AC 1\nR1 a out 1k noiseless\nX1 out 0 modc qflag=0\n.subckt modc b z params: qflag=1\nC1 b z 1n Rpar=1k noisy={qflag}\n.ends",
        ),
        0.,
        1e-20,
    );
}

#[test]
fn open_capacitor_draws_no_dc_current() {
    let n = deck("V1 a 0 1\nR1 a b 1n\nC1 b 0 1u\n.op");
    let op = Engine::default().run_dc_op(&n).unwrap();
    near(op.branch_current_named("V1").unwrap(), 0., 1e-12);
}

#[test]
fn current_source_swept_transfer_matches_unit_ac() {
    let n = deck("I1 0 x DC 1u AC 1 M=4\nR1 x 0 1k");
    let engine = Engine::default();
    let ac = engine.run_ac(&n, &[1.]).unwrap();
    let xf = engine
        .run_swept_transfer_function_with_abort(&n, "x", None, false, &[1.], &NoAbort)
        .unwrap();
    near(ac[0].voltages[0].re, 4000., 1e-7);
    near(xf.sources[0].transfer[0].re, ac[0].voltages[0].re, 1e-7);
}

#[test]
fn invalid_dc_sweeps_are_rejected_before_publishing() {
    let n = deck("I1 0 out 0 M=1e308\nR1 out 0 1\n.dc I1 2 3 1");
    let result = Engine::default().run_dc_sweep2_spec_with_report_and_abort(
        &n,
        "I1",
        &DcSweepSpec::linear(2., 3., 1.),
        None,
        &NoAbort,
    );
    assert!(result.is_err(), "accepted overflowed source");
}

#[test]
fn absent_sweep_source_on_empty_system_is_rejected() {
    let n = deck("R1 0 0 1\n.dc vmissing 1 3 1");
    let result = Engine::default().run_dc_sweep2_spec_with_report_and_abort(
        &n,
        "VMISSING",
        &DcSweepSpec::linear(1., 3., 1.),
        None,
        &NoAbort,
    );
    assert!(result.is_err(), "accepted a missing source");
}

#[test]
fn unrelated_floating_resistor_does_not_load_grounded_nodes() {
    let n = deck("I1 0 a 1e-14\nR1 a 0 1e14\nR2 n m 1k\n.options abstol=1e-19 reltol=1e-7\n.op");
    let op = Engine::default().run_dc_op(&n).unwrap();
    near(op.try_voltage_named("a").unwrap(), 1., 2e-5);
}

#[test]
fn zero_ac_resistance_is_a_short_without_an_observer() {
    let n = deck("V1 a 0 1 AC 1\nR1 a b 1k AC=0\nR2 b 0 1k\n.ac lin 2 1 1k");
    let ac = Engine::default().run_ac(&n, &[1., 1000.]).unwrap();
    for p in ac {
        let b = p
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("b"))
            .unwrap();
        near(p.voltages[b].re, 1., 1e-9);
    }
}
