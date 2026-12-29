//! Independent distributional oracles for voltage observations.
use num_complex::Complex64;
use rspice_core::analysis::measure_signals::evaluate_tran_measurements;
use rspice_core::analysis::transient::TransientResult;
use rspice_core::analysis::{FourierAnalysis, FourierConfig};
use rspice_core::execution::{AnalysisInstanceId, AnalysisKind, AnalysisResultDocument};
use rspice_core::{
    Engine, Netlist, NoAbort, ResourceLimits, VoltageImpulseDerivative, VoltageImpulsePoint,
    VoltageImpulseTrace,
};
use std::f64::consts::TAU;

fn fixture() -> TransientResult {
    let mut step_sizes = vec![1.0 / 128.0; 129];
    step_sizes[0] = 0.0;
    TransientResult {
        instance_unknowns: Vec::new(),
        potential_units: Vec::new(),
        time: (0..=128).map(|i| i as f64 / 128.0).collect(),
        step_sizes,
        voltages: vec![vec![3.0; 129], vec![1.0; 129]],
        branch_currents: vec![],
        num_nodes: 2,
        node_names: vec!["out".into(), "ref".into()],
        branch_names: vec![],
        digital_traces: vec![],
        digital_buses: vec![],
        real_traces: vec![],
        hdl_sources: vec![],
        event_only_nodes: Vec::new(),
        unsaved_device_ops: Vec::new(),
        device_op_traces: vec![],
        store_traces: vec![],
        steady_state: None,
        energy: None,
        wave_files: Vec::new(),
        fft_results: vec![],
        current_impulses: None,
        voltage_impulses: Some(vec![
            VoltageImpulseTrace {
                node_name: "out".into(),
                complete: true,
                points: vec![VoltageImpulsePoint {
                    time: 0.3125,
                    volt_seconds: 0.002,
                }],
                derivatives: vec![VoltageImpulseDerivative {
                    time: 0.3125,
                    order: 1,
                    coefficient: -1e-6,
                }],
            },
            VoltageImpulseTrace {
                node_name: "ref".into(),
                complete: true,
                points: vec![VoltageImpulsePoint {
                    time: 0.3125,
                    volt_seconds: -0.001,
                }],
                derivatives: vec![],
            },
        ]),
    }
}

fn deck(cards: &str) -> Netlist {
    Netlist::parse(&format!(
        "Voltage actions\nR1 out 0 1k\nR2 ref 0 1k\n{cards}\n.end\n"
    ))
    .unwrap()
}
fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 3e-13 * expected.abs().max(1.0),
        "{actual} != {expected}"
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn fourier_voltage_actions_use_exact_time_sign_and_derivative_order() {
    let mut result = fixture();
    result.voltages[0].fill(0.0);
    result.voltages[1].fill(0.0);
    for order in 1..=5 {
        result.voltage_impulses.as_mut().unwrap()[0].derivatives[0].order = order;
        let request = deck(".four 1 4 V(out,ref) {2*V(out)-2*V(ref)}");
        let spectra = rspice_core::engine::evaluate_transient_fourier_results(
            &request,
            &result,
            ResourceLimits::default(),
            &NoAbort,
        )
        .unwrap();
        for (spectrum, weight) in spectra.iter().zip([1.0, 2.0]) {
            close(spectrum.spectrum.dc_component, weight * 0.003);
            for n in 1..=4 {
                let omega = TAU * n as f64;
                let expected = 2.0
                    * weight
                    * Complex64::from_polar(1.0, -omega * 0.3125)
                    * (0.003 - 1e-6 * Complex64::new(0.0, omega).powu(order));
                let h = &spectrum.spectrum.harmonics[n];
                let actual = Complex64::from_polar(h.magnitude, h.phase.to_radians());
                close((actual - expected).norm(), 0.0);
            }
        }
        let histories = result.voltage_impulses.as_ref().unwrap();
        let direct = FourierAnalysis::new(FourierConfig::new(1.0).with_harmonics(4))
            .analyze_impulses_with_abort(
                &result.time,
                &result.voltages[0],
                &[(rspice_core::ImpulseTraceRef::Voltage(&histories[0]), 1.0)],
                &NoAbort,
            )
            .unwrap();
        close(direct.dc_component, 0.002);
        let weighted = FourierAnalysis::new(FourierConfig::new(1.0).with_harmonics(4))
            .analyze_impulses_with_abort(
                &result.time,
                &result.voltages[0],
                &[
                    (rspice_core::ImpulseTraceRef::Voltage(&histories[0]), 1.0),
                    (rspice_core::ImpulseTraceRef::Voltage(&histories[1]), -1.0),
                ],
                &NoAbort,
            )
            .unwrap();
        close(weighted.dc_component, 0.003);
        for (actual, expected) in weighted
            .harmonics
            .iter()
            .zip(&spectra[0].spectrum.harmonics)
        {
            close(actual.magnitude, expected.magnitude);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn fft_voltage_actions_include_window_derivatives_and_finite_samples() {
    let result = fixture();
    let request =
        deck(".options fft fft_mode=1\n.fft {2*V(out,ref)} np=8 window=hann format=unorm");
    let spectra = Engine::default()
        .evaluate_transient_fft_results(&request, &result, &NoAbort)
        .unwrap();
    let x = 0.3125;
    let taper = 0.5 - 0.5 * (TAU * x).cos();
    let slope = std::f64::consts::PI * (TAU * x).sin();
    for (n, bin) in spectra[0].bins.iter().enumerate() {
        let one_sided = if n == 0 || n == 4 { 1.0 } else { 2.0 };
        let omega = TAU * n as f64;
        let expected = 2.0 * one_sided / 0.5
            * Complex64::from_polar(1.0, -omega * x)
            * (Complex64::new(0.003 * taper, 0.0) - 1e-6 * Complex64::new(-slope, omega * taper))
            + match n {
                0 => 4.0,
                1 => -4.0,
                _ => 0.0,
            };
        close(
            (Complex64::new(bin.real, bin.imaginary) - expected).norm(),
            0.0,
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn voltage_integrals_include_actions_and_reject_singular_boundaries() {
    let result = fixture();
    let request = deck(
        ".meas tran area INTEG V(out,ref)\n.meas tran avg AVG V(out,ref)\n.meas tran middle INTEG V(out,ref) FROM=.25 TO=.5\n.meas tran boundary INTEG V(out) TO=.3125\n.meas tran picked FIND area AT=.3125\n.meas tran later FIND area AT=.5\n.meas tran final PARAM {area}\n.meas tran nonlinear RMS V(out)",
    );
    let measured = evaluate_tran_measurements(&request, &result);
    for (name, expected) in [
        ("area", 2.003),
        ("avg", 2.003),
        ("middle", 0.503),
        ("later", 1.003),
        ("final", 2.003),
    ] {
        let value = measured
            .iter()
            .find(|value| value.name.eq_ignore_ascii_case(name))
            .unwrap();
        assert!(value.passed, "{value:?}");
        close(value.value.unwrap(), expected);
    }
    for name in ["boundary", "picked", "nonlinear"] {
        let value = measured
            .iter()
            .find(|value| value.name.eq_ignore_ascii_case(name))
            .unwrap();
        assert!(!value.passed && value.value.is_none(), "{value:?}");
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn voltage_history_coverage_is_explicit_and_legacy_results_stay_readable() {
    let mut result = fixture();
    let request = deck(
        ".meas tran area INTEG V(out)\n.meas tran ground INTEG V(0)\n.meas tran zero INTEG V(out,out)",
    );
    for history in [
        Some(vec![]),
        Some(vec![VoltageImpulseTrace {
            complete: false,
            ..result.voltage_impulses.as_ref().unwrap()[0].clone()
        }]),
    ] {
        result.voltage_impulses = history;
        let values = evaluate_tran_measurements(&request, &result);
        assert!(!values[0].passed, "{:?}", values[0]);
        for value in &values[1..] {
            assert!(value.passed, "{value:?}");
            close(value.value.unwrap(), 0.0);
        }
    }
    result.voltage_impulses = None;
    let values = evaluate_tran_measurements(&request, &result);
    close(values[0].value.unwrap(), 3.0);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn voltage_actions_round_trip_typed_documents_without_changing_finite_samples() {
    let result = fixture();
    result.validate_impulses().unwrap();
    let document = AnalysisResultDocument::from_transient(
        AnalysisInstanceId::new(AnalysisKind::Tran, 0),
        &result,
        None,
        vec![],
    )
    .unwrap()
    .build()
    .unwrap();
    let json = document.to_json().unwrap();
    let restored = AnalysisResultDocument::from_json(&json).unwrap();
    assert_eq!(document, restored);
    let mut wire: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        wire["payload"]["voltageImpulses"][0]["points"][0]["voltSeconds"],
        0.002
    );
    wire["payload"]
        .as_object_mut()
        .unwrap()
        .remove("voltageImpulses");
    AnalysisResultDocument::from_json(&wire.to_string()).unwrap();
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn voltage_actions_validate_identity_order_and_finite_coefficients() {
    for case in 0..8 {
        let mut result = fixture();
        let traces = result.voltage_impulses.as_mut().unwrap();
        match case {
            0 => traces[0].node_name.clear(),
            1 => traces[0].node_name = "unknown".into(),
            2 => traces[1].node_name = "OUT".into(),
            3 => traces[0].points[0].volt_seconds = f64::NAN,
            4 => traces[0].points[0].volt_seconds = 0.0,
            5 => traces[0].points[0].time = 2.0,
            6 => traces[0].derivatives[0].order = 0,
            7 => {
                let point = traces[0].points[0];
                traces[0].points.push(point);
            }
            _ => unreachable!(),
        }
        assert!(result.validate_impulses().is_err(), "case {case}");
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn voltage_actions_follow_hierarchy_aliases_and_authoritative_numeric_nodes() {
    let mut result = fixture();
    result.node_names[0] = "7".into();
    result.voltage_impulses.as_mut().unwrap()[0].node_name = "7".into();
    let request = Netlist::parse("Alias voltage actions\nX1 7 0 CELL\n.SUBCKT CELL A B\nR1 A B 1\n.ENDS\n.meas tran direct INTEG V(7)\n.meas tran alias INTEG V(X1:A)\n.meas tran zero INTEG V(X1:B)\n.meas tran wrong INTEG V(1)\n.end\n").unwrap();
    let values = evaluate_tran_measurements(&request, &result);
    for value in &values[..2] {
        assert!(value.passed, "{value:?}");
        close(value.value.unwrap(), 3.002);
    }
    assert!(values[2].passed, "{:?}", values[2]);
    close(values[2].value.unwrap(), 0.0);
    assert!(!values[3].passed, "{:?}", values[3]);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn voltage_actions_survive_compression_and_abort_is_retryable() {
    use rspice_core::abort_signal::CountingAbort;
    use rspice_core::engine::CompressionConfig;
    let result = fixture();
    let request = deck(".tran .01 1\n.meas tran area INTEG V(out)");
    let engine = Engine::default();
    let compressed = engine
        .compress_transient_result_with_abort(
            &request,
            &result,
            &CompressionConfig::default(),
            &NoAbort,
        )
        .unwrap();
    assert!(compressed.time.len() < result.time.len());
    assert_eq!(compressed.voltage_impulses, result.voltage_impulses);
    compressed.validate().unwrap();
    let expanded = TransientResult::try_from(compressed).unwrap();
    assert_eq!(expanded.voltage_impulses, result.voltage_impulses);
    let request = deck(".four 1 4 V(out,ref)");
    let mut completed = false;
    for polls in 0..256 {
        let abort = CountingAbort::new(polls);
        match rspice_core::engine::evaluate_transient_fourier_results(
            &request,
            &result,
            ResourceLimits::default(),
            &abort,
        ) {
            Err(rspice_core::SimulationError::Aborted) => {}
            Ok(_) => {
                completed = true;
                break;
            }
            Err(error) => panic!("{error}"),
        }
    }
    assert!(completed);
    rspice_core::engine::evaluate_transient_fourier_results(
        &request,
        &result,
        ResourceLimits::default(),
        &NoAbort,
    )
    .unwrap();
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn voltage_integral_seams_own_each_action_once() {
    let mut result = fixture();
    let trace = &mut result.voltage_impulses.as_mut().unwrap()[0];
    trace.derivatives.clear();
    trace.points = [0.0, 0.5, 1.0]
        .map(|time| VoltageImpulsePoint {
            time,
            volt_seconds: 0.002,
        })
        .to_vec();
    let values = evaluate_tran_measurements(
        &deck(
            ".meas tran all INTEG V(out)\n.meas tran first INTEG V(out) TO=.5\n.meas tran last INTEG V(out) FROM=.5",
        ),
        &result,
    );
    for (value, expected) in values.iter().zip([3.004, 1.502, 1.502]) {
        assert!(value.passed, "{value:?}");
        close(value.value.unwrap(), expected);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ccvs_capacitive_event_keeps_voltage_actions_out_of_finite_samples() {
    let deck=Netlist::parse("CCVS differentiator event\nV1 in 0 PWL(0 0 1n 0 1n 1 2n 1)\nC1 in 0 2p\nH1 out 0 V1 3\nC2 out 0 5p\nR2 out 0 10\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save v(out) i(v1) i(h1) i(c1) i(c2) i(r2)\n.end\n").unwrap();
    let mut config = rspice_core::SimulationConfig::default();
    config.convergence_config.gmin_target = 0.0;
    let result = Engine::new(config).run_tran(&deck, 2e-9, 5e-12).unwrap();
    for (&time, &voltage) in result
        .time
        .iter()
        .zip(result.try_voltage_waveform_named("out").unwrap())
    {
        assert!(
            voltage.abs() < 1e-10,
            "finite V(out) at {time:e}: {voltage:e}; the voltage action is separate"
        );
    }
    let trace = result
        .voltage_impulses
        .as_ref()
        .expect("voltage action coverage")
        .iter()
        .find(|trace| trace.node_name.eq_ignore_ascii_case("out"))
        .unwrap();
    assert!(trace.complete);
    let point = trace
        .points
        .iter()
        .find(|point| point.time == 1e-9)
        .unwrap();
    // I(V1)=-Cin*delta, V(out)=Rm*I(V1). The output capacitor
    // contributes Cout*dV(out)/dt, so I(H1) also has delta-prime.
    assert!((point.volt_seconds + 6e-12).abs() < 1e-24);
    let current=result.current_impulses.as_ref().unwrap().iter().find(|trace| matches!(&trace.owner,rspice_core::CurrentImpulseOwner::Branch {branch_name} if branch_name.eq_ignore_ascii_case("h1"))).unwrap();
    assert!(current.complete);
    let point = current
        .points
        .iter()
        .find(|point| point.time == 1e-9)
        .unwrap();
    assert!((point.charge_coulombs - 6e-13).abs() < 1e-25);
    let derivative = current
        .derivatives
        .iter()
        .find(|point| point.time == 1e-9 && point.order == 1)
        .unwrap();
    assert!((derivative.coefficient - 3e-23).abs() < 1e-35);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ccvs_voltage_action_changes_inductor_flux_at_the_exact_event() {
    let deck=Netlist::parse("CCVS winding event\nV1 in 0 PWL(0 0 1n 0 1n 1 3n 1)\nC1 in 0 2p\nH1 out 0 V1 3\nR1 out winding 1\nL1 winding 0 5n\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save v(out) v(winding) i(v1) i(h1) i(l1)\n.end\n").unwrap();
    let mut config = rspice_core::SimulationConfig::default();
    config.convergence_config.gmin_target = 0.0;
    let result = Engine::new(config).run_tran(&deck, 3e-9, 5e-12).unwrap();
    for (&time, &current) in result
        .time
        .iter()
        .zip(result.try_branch_current_waveform_named("l1").unwrap())
    {
        // The event row is its left limit, as ngspice publishes it.
        let expected = if time <= 1e-9 {
            0.0
        } else {
            -1.2e-3 * (-(time - 1e-9) / 5e-9).exp()
        };
        assert!(
            (current - expected).abs() < 1e-9,
            "I(L1) at {time:e}: {current:e} != {expected:e}"
        );
    }
    for node in ["out", "winding"] {
        let trace = result
            .voltage_impulses
            .as_ref()
            .expect("voltage action coverage")
            .iter()
            .find(|trace| trace.node_name.eq_ignore_ascii_case(node))
            .unwrap();
        assert!(trace.complete);
        let point = trace
            .points
            .iter()
            .find(|point| point.time == 1e-9)
            .unwrap();
        assert!((point.volt_seconds + 6e-12).abs() < 1e-24);
    }
}

fn ccvs_engine() -> Engine {
    let mut config = rspice_core::SimulationConfig::default();
    config.convergence_config.gmin_target = 0.0;
    Engine::new(config)
}

fn action_current<'a>(
    result: &'a TransientResult,
    name: &str,
) -> &'a rspice_core::CurrentImpulseTrace {
    result.current_impulses.as_ref().unwrap().iter().find(|trace| matches!(&trace.owner,
        rspice_core::CurrentImpulseOwner::Branch {branch_name} if branch_name.eq_ignore_ascii_case(name))).unwrap()
}

fn action_voltage<'a>(result: &'a TransientResult, name: &str) -> &'a VoltageImpulseTrace {
    result
        .voltage_impulses
        .as_ref()
        .unwrap()
        .iter()
        .find(|trace| trace.node_name.eq_ignore_ascii_case(name))
        .unwrap()
}

fn action_close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= 2e-12 * expected.abs(),
        "{actual:e} != {expected:e}"
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn forced_capacitor_jump_owns_charge_once_with_other_devices_and_after_resume() {
    use rspice_core::engine::TransientStartupMode;
    use rspice_core::numerics::integration::IntegrationMethod;
    for extra in ["", "B1 a 0 I=0", "V2 b 0 0\nD1 b 0 dm\n.model dm D(Is=1p)"] {
        let deck = Netlist::parse(&format!(
            "forced charge\nV1 a 0 PWL(0 0 1n 0 1n 1)\nC1 a 0 1p\nR1 a 0 1k\n{extra}\n\
             .tran 100p 3n\n.meas tran peak MAX I(C1) FROM=1.5n TO=2.5n\n\
             .meas tran q INTEG I(C1) FROM=0 TO=3n\n.end"
        ))
        .unwrap();
        for integration_method in [IntegrationMethod::Trapezoidal, IntegrationMethod::Gear2] {
            let engine = Engine::new(rspice_core::SimulationConfig {
                integration_method,
                ..Default::default()
            });
            let (run, schedule) = engine
                .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                    &deck,
                    3e-9,
                    100e-12,
                    TransientStartupMode::OperatingPoint,
                    &[0.5e-9, 1e-9],
                    &NoAbort,
                )
                .unwrap();
            let measurements = evaluate_tran_measurements(&deck, &run);
            assert!(measurements[0].value.unwrap().abs() < 1e-10, "{extra}");
            assert!(
                (measurements[1].value.unwrap() - 1e-12).abs() < 1e-20,
                "{extra}"
            );
            let verify = |result: &TransientResult, count| {
                for (branch, charge) in [("C1", 1e-12), ("V1", -1e-12)] {
                    let actions = action_current(result, branch);
                    assert!(actions.complete);
                    assert_eq!(actions.points.len(), count, "{extra}, {branch}");
                    for action in &actions.points {
                        assert_eq!(action.time, 1e-9);
                        action_close(action.charge_coulombs, charge);
                    }
                }
                let current = result.try_branch_current_waveform_named("C1").unwrap();
                assert!(current.iter().all(|i| i.abs() < 1e-10), "{extra}");
            };
            verify(&run, 1);
            assert_eq!(schedule.len(), 2);
            for (saved, count) in schedule.iter().zip([1, 0]) {
                let (resumed, _) = engine
                    .run_tran_resume_with_abort(&deck, &saved.checkpoint, 3e-9, 100e-12, &NoAbort)
                    .unwrap();
                verify(&resumed, count);
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn collapsed_source_ramps_preserve_capacitor_charge_when_extending_a_checkpoint() {
    let engine = Engine::default();
    // All four waveforms fall from 1 V to 0 V at 1 ns. The positive
    // durations in the last three cards disappear on the source clock.
    // The PRBS ramp would still be distinct at the original stop of 250 ps.
    for source in [
        "PWL(0 1 1n 1 1n 0)",
        "LFSR(0 1 0 8e-26 8e-26 2e9 3 [2,5])",
        "PULSE(0 1 -1n 1n 1e-27 1n 4n)",
        "PWL(0 1 1e-27 0 4n 0) TD=1n",
    ] {
        // A behavioral device takes the nonlinear charge-event path.
        let deck = Netlist::parse(&format!(
            "forced charge\nV1 a 0 {source}\nC1 a 0 1p\nR1 a 0 1k\nB1 a 0 I=0\n.tran 100p 2n\n.end"
        ))
        .unwrap();
        let verify = |result: &TransientResult| {
            assert!(result.current_impulses.is_some(), "{source}");
            for (name, charge) in [("C1", -1e-12), ("V1", 1e-12)] {
                let trace = action_current(result, name);
                assert!(trace.complete);
                assert_eq!(trace.points.len(), 1, "{source}");
                assert_eq!(trace.points[0].time, 1e-9);
                action_close(trace.points[0].charge_coulombs, charge);
            }
            let current = result.try_branch_current_waveform_named("C1").unwrap();
            assert!(current.iter().all(|i| i.abs() < 1e-10), "{source}");
        };
        verify(&engine.run_tran(&deck, 2e-9, 100e-12).unwrap());
        let (_, saved) = engine
            .run_tran_checkpointed_with_abort(&deck, 250e-12, 100e-12, &NoAbort)
            .unwrap();
        let checkpoint = saved.into_checkpoint().unwrap();
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&deck, &checkpoint, 2e-9, 100e-12, &NoAbort)
            .unwrap();
        verify(&resumed);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn signed_sine_bursts_preserve_the_activation_charge_and_profile_tail() {
    // LTspice 26.1.1 and QSPICE64 jump at TD for a negative frequency
    // with NCYCLES. Only LTspice freezes the envelope after the burst.
    for profile in ["ltspice", "qspice"] {
        let deck = Netlist::parse(&format!(
            "burst charge\n.options rspice_dialect={profile}\n\
             V1 a 0 SIN(0 1 -1k .5m 0 0 .25)\nC1 a 0 1p\nR1 a 0 1k\nB1 a 0 I=0\n\
             V2 b 0 AC 1 SIN(1 2 1k 0 200 0 1.25)\nR2 b 0 1k\n.tran 10u 4m\n.end"
        ))
        .unwrap();
        let run = Engine::default().run_tran(&deck, 4e-3, 10e-6).unwrap();
        let trace = action_current(&run, "C1");
        assert_eq!(trace.points.len(), 1);
        assert_eq!(trace.points[0].time, 0.5e-3);
        action_close(trace.points[0].charge_coulombs, 1e-12);
        let tail = run.try_voltage_waveform_named("b").unwrap();
        let age = if profile == "ltspice" {
            1.25e-3_f64
        } else {
            4e-3_f64
        };
        let expected = 1.0 + 2.0 * (-200.0 * age).exp();
        assert!((tail.last().unwrap() - expected).abs() < 1e-10);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn adjacent_physical_jumps_do_not_chain_across_a_resolvable_interval() {
    let first = 1.25_f64;
    let middle = first + 7. * f64::EPSILON;
    let last = first + 14. * f64::EPSILON;
    let stop = last + 4096. * f64::EPSILON;
    let deck = Netlist::parse(&format!(
        "overlapping jumps\n\
         V1 x 0 PWL(0 0 0 1 1 1) TD={first:e}\nC1 x 0 1p\nR1 x 0 1k\n\
         V2 y 0 PWL(0 0 0 1 1 1) TD={middle:e}\nC2 y 0 1p\nR2 y 0 1k\n\
         V3 z 0 PWL(0 0 0 1 1 1) TD={last:e}\nC3 z 0 1p\nR3 z 0 1k\n.end"
    ))
    .unwrap();
    let run = Engine::default().run_tran(&deck, stop, first / 8.).unwrap();
    for (branch, time) in [("C1", first), ("C2", last), ("C3", last)] {
        let current = action_current(&run, branch);
        assert_eq!(current.points.len(), 1);
        assert_eq!(current.points[0].time, time);
        action_close(current.points[0].charge_coulombs, 1e-12);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn adjacent_voltage_and_current_jumps_preserve_both_capacitor_charges() {
    let first = 1e-9_f64;
    let last = first.next_up();
    let stop = f64::from_bits(last.to_bits() + 4096);
    for (td_v, td_i) in [(first, last), (last, first)] {
        let deck = Netlist::parse(&format!(
            "nearby independent jumps\n\
             V1 x 0 PWL(0 0 0 1 1 1) TD={td_v:e}\nRx x 0 1k\nC1 x 0 1p\n\
             I2 0 v PWL(0 0 0 1 1 1) TD={td_i:e}\nR1 v 0 1e18\nC2 v 0 {:e}\n.end",
            stop - last
        ))
        .unwrap();
        let run = Engine::default().run_tran(&deck, stop, first / 8.).unwrap();
        let edge = run.time.iter().position(|&t| t == last).unwrap();
        assert_eq!(run.try_voltage_waveform_named("x").unwrap()[edge], 0.);
        let current = action_current(&run, "C1");
        assert_eq!(current.points.len(), 1);
        assert_eq!(current.points[0].time, last);
        action_close(current.points[0].charge_coulombs, 1e-12);
        let volts = run.try_voltage_waveform_named("v").unwrap();
        assert_eq!(volts[edge], 0.);
        assert!((volts.last().unwrap() - 1.).abs() < 1e-12);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn overlapping_pat_edges_keep_the_clipped_ramp_charge() {
    // At 1 ns the falling ramp has already traversed a quarter of its
    // span. Its tail meets either the next rise or the finite final hold.
    for (repeats, end, step) in [(-1, 2.5e-9, 0.25e-12), (0, 2e-9, -0.25e-12)] {
        let deck = Netlist::parse(&format!(
            "overlap\nV1 a 0 PAT(1 0 0 2n 2n 1.5n b10) R={repeats}\n\
             C1 a 0 1p\nR1 a 0 1k\n.tran 10p 3n\n.end"
        ))
        .unwrap();
        let run = Engine::default().run_tran(&deck, 3e-9, 10e-12).unwrap();
        let trace = action_current(&run, "C1");
        assert_eq!(trace.points.len(), 2);
        for (p, (time, charge)) in trace.points.iter().zip([(1e-9, -0.25e-12), (end, step)]) {
            action_close(p.time, time);
            action_close(p.charge_coulombs, charge);
        }
        let current = run.try_branch_current_waveform_named("C1").unwrap();
        let i = run.time.partition_point(|t| *t < 1.5e-9);
        action_close(current[i], -0.5e-3);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn pat_initial_hold_ends_after_the_last_pattern() {
    // The final pattern ends at -2 s. The initial high level lasts until
    // TD + TR/2 = 2.25 s, when the low tail takes over.
    let deck = Netlist::parse(
        "advanced PAT\nV1 a 0 PAT(1 0 -10 24.5 1 1 b10) R=3\n\
         C1 a 0 1p\nR1 a 0 1k\n.tran .1 6\n.end",
    )
    .unwrap();
    let run = Engine::default().run_tran(&deck, 6.0, 0.1).unwrap();
    let trace = action_current(&run, "C1");
    assert_eq!(trace.points.len(), 1);
    assert_eq!(trace.points[0].time, 2.25);
    action_close(trace.points[0].charge_coulombs, -1e-12);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn pattern_and_exponential_corners_keep_regular_and_impulsive_capacitor_currents_separate() {
    for (source, final_voltage, step) in [
        ("PAT(1 0 0 100p 100p 1n b10) R=0", 0.0, false),
        ("EXP(1 0 1n 100p 3n 1n)", (-10.0_f64).exp(), false),
        (
            "EXP(0 1 1n 100p 300p 300p 3n 2)",
            (-7.0_f64 / 3.0).exp() - (-10.0_f64).exp(),
            false,
        ),
        ("EXP(1 0 1n 0 3n 1n)", 0.0, true),
    ] {
        let deck = Netlist::parse(&format!(
            "source corners\nV1 a 0 {source}\nC1 a 0 1p\nR1 a 0 1k\n.tran 10p 2n\n.end"
        ))
        .unwrap();
        let run = Engine::default().run_tran(&deck, 2e-9, 10e-12).unwrap();
        let voltage = run.try_voltage_waveform_named("a").unwrap();
        assert!((voltage.last().unwrap() - final_voltage).abs() < 1e-12);
        let current = run.try_branch_current_waveform_named("C1").unwrap();
        if step {
            let trace = action_current(&run, "C1");
            assert_eq!(trace.points.len(), 1);
            assert_eq!(trace.points[0].time, 1e-9);
            action_close(trace.points[0].charge_coulombs, -1e-12);
            assert!(current.iter().all(|i| i.abs() < 1e-10));
        } else {
            assert!(current.iter().any(|i| *i < -1e-3));
            assert!(
                run.current_impulses
                    .iter()
                    .flatten()
                    .all(|trace| trace.points.is_empty())
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn modulated_carriers_drive_clamped_capacitors_through_startup_and_delay() {
    use std::f64::consts::{FRAC_PI_4, TAU};
    for (source, final_voltage, jump) in [
        (
            "SFFM(0 1 200meg 0.5 100meg 1n 0 0)",
            (TAU * 0.4 + 0.5 * (TAU * 0.2).sin()).sin(),
            None,
        ),
        (
            "AM(0 0.5 2 20meg 1g 1n 45 90)",
            0.5 + 2.0 * (FRAC_PI_4 + TAU * 0.02).sin(),
            Some(0.5 + 2.0 * FRAC_PI_4.sin()),
        ),
    ] {
        let deck = Netlist::parse(&format!(
            "modulated source\nV1 a 0 {source}\nC1 a 0 1p\nR1 a 0 1k\n.tran 100p 2n\n.end"
        ))
        .unwrap();
        let run = Engine::default().run_tran(&deck, 2e-9, 100e-12).unwrap();
        let voltage = run.try_voltage_waveform_named("a").unwrap();
        action_close(*voltage.last().unwrap(), final_voltage);
        let current = run.try_branch_current_waveform_named("C1").unwrap();
        assert!(current.iter().any(|i| i.abs() > 1e-3));
        if let Some(jump) = jump {
            for (branch, sign) in [("C1", 1.0), ("V1", -1.0)] {
                let trace = action_current(&run, branch);
                assert_eq!(trace.points.len(), 1);
                assert_eq!(trace.points[0].time, 1e-9);
                action_close(trace.points[0].charge_coulombs, sign * jump * 1e-12);
            }
        } else {
            assert!(
                run.current_impulses
                    .iter()
                    .flatten()
                    .all(|trace| trace.points.is_empty())
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn a_series_resistor_prevents_a_forced_capacitor_jump() {
    let deck = Netlist::parse(
        "finite charging current\nV1 in 0 PWL(0 0 1n 0 1n 1)\nR1 in a 1k\nC1 a 0 1p\n\
         B1 other 0 V=if(V(in)>0.5,1,0)\nR2 other 0 1k\n.tran 10p 3n\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, 3e-9, 10e-12).unwrap();
    let v = result.try_voltage_waveform_named("a").unwrap();
    assert!((v.last().unwrap() - (1. - (-2_f64).exp())).abs() < 1e-3);
    assert!(result.current_impulses.is_none());
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn unsupported_forced_capacitor_jump_does_not_become_a_finite_step_current() {
    let deck = Netlist::parse(
        "unavailable charge equations\nV1 a 0 PWL(0 0 1n 0 1n 1)\nC1 a 0 1p\n\
         R1 a 0 1k\nB1 a 0 I=if(V(a)>0.5,1m,0)\n.tran 100p 3n\n.end",
    )
    .unwrap();
    let message = Engine::default()
        .run_tran(&deck, 3e-9, 100e-12)
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("V1") && message.contains("capacitor charge jump"),
        "{message}"
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ccvs_cascade_preserves_second_derivatives_and_controlled_observations() {
    let deck=Netlist::parse("Cascaded CCVS actions\nV1 in 0 PWL(0 0 1n 0 1n 1 2n 1)\nC1 in 0 2p\nH1 out 0 V1 3\nC2 out 0 5p\nR2 out 0 10\nH2 next 0 H1 7\nC3 next 0 11p\nR3 next 0 100\nG1 g 0 out 0 2\nRG g 0 1\nF1 f 0 H1 -2\nRF f 0 1\nE1 e 0 out 0 -2\nRE e 0 1\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n").unwrap();
    let result = ccvs_engine().run_tran(&deck, 2e-9, 5e-12).unwrap();
    for (name, delta, derivatives) in [
        ("v1", -2e-12, vec![]),
        ("c1", 2e-12, vec![]),
        ("h1", 6e-13, vec![3e-23]),
        ("c2", 0.0, vec![-3e-23]),
        ("r2", -6e-13, vec![]),
        ("h2", -4.2e-14, vec![-4.83e-23, -2.31e-33]),
        ("c3", 0.0, vec![4.62e-23, 2.31e-33]),
        ("g1", -1.2e-11, vec![]),
        ("f1", -1.2e-12, vec![-6e-23]),
        ("e1", -12e-12, vec![]),
    ] {
        let trace = action_current(&result, name);
        assert!(trace.complete, "{name}");
        let points: Vec<_> = trace.points.iter().filter(|p| p.time == 1e-9).collect();
        if delta == 0.0 {
            assert!(points.is_empty(), "{name}");
        } else {
            assert_eq!(points.len(), 1, "{name}");
            action_close(points[0].charge_coulombs, delta);
        }
        let actual: Vec<_> = trace
            .derivatives
            .iter()
            .filter(|p| p.time == 1e-9)
            .collect();
        assert_eq!(actual.len(), derivatives.len(), "{name}");
        for (order, (point, expected)) in actual.iter().zip(derivatives).enumerate() {
            assert_eq!(point.order, order as u32 + 1);
            action_close(point.coefficient, expected);
        }
    }
    let voltage = action_voltage(&result, "next");
    action_close(
        voltage
            .points
            .iter()
            .find(|p| p.time == 1e-9)
            .unwrap()
            .volt_seconds,
        4.2e-12,
    );
    action_close(
        voltage
            .derivatives
            .iter()
            .find(|p| p.time == 1e-9 && p.order == 1)
            .unwrap()
            .coefficient,
        2.1e-22,
    );
    for node in ["out", "next", "g", "f", "e"] {
        assert!(
            result
                .try_voltage_waveform_named(node)
                .unwrap()
                .iter()
                .all(|v| v.abs() < 1e-10),
            "{node}"
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ccvs_source_slope_changes_have_finite_voltage_and_capacitor_charge() {
    let deck=Netlist::parse("CCVS source jets\nV1 in 0 PWL(0 0 1n 1 2n 1 3n 0)\nC1 in 0 2p\nH1 out 0 V1 3\nC2 out 0 5p\nR2 out 0 10\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n").unwrap();
    let result = ccvs_engine().run_tran(&deck, 4e-9, 5e-12).unwrap();
    let voltage = result.try_voltage_waveform_named("out").unwrap();
    // V(out) left of a corner is 3 Ohm * I(V1), the C1 companion current. A
    // trapezoidal step forms it as (2 C1 / h) (v_n - v_{n-1}) - i_{n-1}: each
    // unit-magnitude node value carries at most two roundings (source
    // evaluation and solve), so the difference adds at most 4 C1 eps / h, and
    // the trapezoidal rule carries every earlier step's addition forward
    // undamped. Since the order-one restart at the previous corner, I(V1) is
    // therefore exact to sum(4 C1 eps / h). A tiny restart step dominates the
    // sum: 2.8 fs after a corner gives 6e-13 A.
    let current_roundoff = |previous_corner: f64, time: f64| -> f64 {
        let inverse_steps: f64 = result
            .time
            .windows(2)
            .filter(|step| step[0] >= previous_corner && step[1] <= time)
            .map(|step| 1.0 / (step[1] - step[0]))
            .sum();
        4.0 * 2e-12 * f64::EPSILON * inverse_steps
    };
    // t = 0 is the operating point and each corner row its left limit, as
    // ngspice and Xyce publish them.
    let mut previous_corner = 0.0;
    for (time, expected) in [(0.0, 0.0), (1e-9, -0.006), (2e-9, 0.0), (3e-9, 0.006)] {
        let i = result.time.iter().position(|&t| t == time).unwrap();
        let roundoff = 3.0 * current_roundoff(previous_corner, time);
        assert!(
            (voltage[i] - expected).abs() <= roundoff,
            "V(out) at {time:e}: {} (roundoff bound {roundoff:e})",
            voltage[i]
        );
        previous_corner = time;
    }
    // Each corner steps V(out) = 3 Ohm * I(V1) by 3 * C1 * 1 V/ns = 6 mV, so
    // H1 delivers C2 * 6 mV = 3e-14 C, exact to C2 * 3 Ohm times the
    // current's roundoff.
    let h1 = action_current(&result, "h1");
    let mut previous_corner = 0.0;
    for (time, expected) in [(0.0, 3e-14), (1e-9, -3e-14), (2e-9, -3e-14), (3e-9, 3e-14)] {
        let roundoff = 5e-12 * 3.0 * current_roundoff(previous_corner, time);
        let actual = h1
            .points
            .iter()
            .find(|p| p.time == time)
            .unwrap()
            .charge_coulombs;
        assert!(
            (actual - expected).abs() <= roundoff.max(2e-12 * expected.abs()),
            "H1 charge at {time:e}: {actual:e} != {expected:e} (roundoff bound {roundoff:e})"
        );
        previous_corner = time;
    }
    assert!(
        action_voltage(&result, "out")
            .points
            .iter()
            .all(|p| p.volt_seconds.abs() < 1e-24)
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn linear_actions_survive_live_delivery_compression_and_packed_restart() {
    use rspice_core::engine::{
        CompressionConfig, SpiceDialect, TransientCheckpoint, TransientCheckpointEncoding,
        TransientStartupMode,
    };
    use rspice_core::numerics::integration::IntegrationMethod;
    #[derive(Default)]
    struct Live(
        std::sync::Mutex<(
            Vec<VoltageImpulseTrace>,
            Vec<rspice_core::CurrentImpulseTrace>,
        )>,
    );
    impl rspice_core::AbortSignal for Live {
        fn is_aborted(&self) -> bool {
            false
        }
        fn observe_transient_sample(&self, sample: rspice_core::abort_signal::TransientSample<'_>) {
            if let (Some(voltage), Some(current)) =
                (sample.voltage_impulses, sample.current_impulses)
            {
                let mut saved = self.0.lock().unwrap();
                *saved = (voltage.to_vec(), current.to_vec());
            }
        }
    }
    for (text, startup) in [
        (
            "CCVS retained actions\nV1 in 0 PWL(0 0 1n 0 1n 1 2n 1 2n 0 4n 0)\nC1 in 0 2p\nH1 out 0 V1 3\nC2 out 0 5p\nR2 out 0 10\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n",
            TransientStartupMode::OperatingPoint,
        ),
        (
            "Capacitor IC retained actions\nV1 in 0 PWL(0 0 1n 0 1n 1 2n 1 2n 0 4n 0)\nC1 in 0 2p IC=0\nH1 out 0 V1 3\nC2 out 0 5p IC=0\nR2 out 0 10\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n",
            TransientStartupMode::Uic,
        ),
        (
            "Current-driven retained actions\nI1 0 out PWL(0 0 1n 0 1n 1m 2n 1m 2n 0 4n 0)\nR1 out winding 10\nL1 winding 0 5n\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n",
            TransientStartupMode::OperatingPoint,
        ),
    ] {
        let deck = Netlist::parse(text).unwrap();
        for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
            for method in [
                IntegrationMethod::Trapezoidal,
                IntegrationMethod::Gear2,
                IntegrationMethod::TrapGear,
            ] {
                let mut config = rspice_core::SimulationConfig {
                    spice_dialect: dialect,
                    integration_method: method,
                    ..Default::default()
                };
                config.convergence_config.gmin_target = 0.0;
                let engine = Engine::new(config);
                let live = Live::default();
                let (full, schedule) = engine
                    .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                        &deck,
                        4e-9,
                        5e-12,
                        startup,
                        &[1e-9, 1.5e-9],
                        &live,
                    )
                    .unwrap();
                let observed = live.0.lock().unwrap();
                assert_eq!(Some(&observed.0), full.voltage_impulses.as_ref());
                assert_eq!(Some(&observed.1), full.current_impulses.as_ref());
                drop(observed);
                let compressed = engine
                    .compress_transient_result_with_abort(
                        &deck,
                        &full,
                        &CompressionConfig::default(),
                        &NoAbort,
                    )
                    .unwrap();
                compressed.validate().unwrap();
                assert_eq!(compressed.voltage_impulses, full.voltage_impulses);
                assert_eq!(compressed.current_impulses, full.current_impulses);
                for saved in schedule {
                    let checkpoint = TransientCheckpoint::from_bytes(
                        &saved
                            .checkpoint
                            .to_bytes(TransientCheckpointEncoding::Packed)
                            .unwrap(),
                    )
                    .unwrap();
                    let (resumed, _) = engine
                        .run_tran_resume_with_abort(
                            &deck,
                            &checkpoint,
                            4e-9,
                            5e-12,
                            &rspice_core::NoAbort,
                        )
                        .unwrap();
                    let offset = full
                        .time
                        .iter()
                        .position(|&t| t == checkpoint.time)
                        .unwrap();
                    assert_eq!(resumed.time, full.time[offset..], "{dialect:?}/{method:?}");
                    for (a, b) in resumed
                        .voltages
                        .iter()
                        .zip(&full.voltages)
                        .chain(resumed.branch_currents.iter().zip(&full.branch_currents))
                    {
                        assert_eq!(a, &b[offset..], "{dialect:?}/{method:?}");
                    }
                    let mut voltages = full.voltage_impulses.clone().unwrap();
                    for trace in &mut voltages {
                        trace.points.retain(|p| p.time > checkpoint.time);
                        trace.derivatives.retain(|p| p.time > checkpoint.time);
                    }
                    assert_eq!(resumed.voltage_impulses, Some(voltages));
                    let mut currents = full.current_impulses.clone().unwrap();
                    for trace in &mut currents {
                        trace.points.retain(|p| p.time > checkpoint.time);
                        trace.derivatives.retain(|p| p.time > checkpoint.time);
                    }
                    assert_eq!(resumed.current_impulses, Some(currents));
                }
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ccvs_uic_preserves_authored_capacitor_charge_and_winding_flux() {
    use rspice_core::engine::TransientStartupMode;
    let deck=Netlist::parse("CCVS IC transition\nV1 in 0 1\nC1 in 0 2p IC=.25\nH1 out 0 V1 3\nL1 out 0 5n IC=.002\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n").unwrap();
    let result = ccvs_engine()
        .run_tran_with_startup_mode_and_abort(
            &deck,
            1e-9,
            5e-12,
            TransientStartupMode::Uic,
            &NoAbort,
        )
        .unwrap();
    // Cin*(1-.25) transfers -4.5 pV*s, changing the winding current
    // by -0.9 mA from the authored 2 mA, independently of the first dt.
    action_close(
        action_voltage(&result, "out").points[0].volt_seconds,
        -4.5e-12,
    );
    // t = 0 publishes the authored 2 mA, as Xyce 7.10 does under UIC.
    let winding = result.try_branch_current_waveform_named("l1").unwrap();
    action_close(winding[0], 0.002);
    for &current in &winding[1..] {
        action_close(current, 0.0011);
    }
    action_close(
        action_current(&result, "v1").points[0].charge_coulombs,
        -1.5e-12,
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ccvs_current_forcing_and_mutual_flux_keep_original_polarities() {
    let deck=Netlist::parse("CCVS coupled flux\nV1 in 0 PWL(0 0 1n 0 1n 1 4n 1)\nI1 0 in PWL(0 0 1n 0 1n .0001 4n .0001)\nC1 in 0 2p\nH1 out 0 V1 3\nL1 out 0 5n\nL2 secondary 0 20n\nK1 L1 L2 .2\nR2 secondary 0 10\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n").unwrap();
    let result = ccvs_engine().run_tran(&deck, 4e-9, 5e-12).unwrap();
    let event = result.time.iter().position(|&time| time == 1e-9).unwrap();
    // The event row is its left limit, where nothing has moved yet, as
    // ngspice publishes it; the -6 pV*s action below carries the jump.
    for current in ["l1", "l2"] {
        assert_eq!(
            result.try_branch_current_waveform_named(current).unwrap()[event],
            0.0
        );
    }
    for node in ["out", "secondary"] {
        assert_eq!(result.try_voltage_waveform_named(node).unwrap()[event], 0.0);
    }
    action_close(
        action_voltage(&result, "out")
            .points
            .iter()
            .find(|p| p.time == 1e-9)
            .unwrap()
            .volt_seconds,
        -6e-12,
    );
    assert!(action_voltage(&result, "secondary").points.is_empty());
    assert!(action_current(&result, "i1").points.is_empty());
    assert!(action_current(&result, "i1").derivatives.is_empty());
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn current_driven_inductor_keeps_flux_actions_out_of_finite_voltage() {
    let deck = Netlist::parse("Current-driven winding\nI1 0 out PWL(0 0 1n 0 1n 1m 2n 1m)\nL1 out 0 5n\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n").unwrap();
    let result = ccvs_engine().run_tran(&deck, 2e-9, 5e-12).unwrap();
    for (&time, &voltage) in result
        .time
        .iter()
        .zip(result.try_voltage_waveform_named("out").unwrap())
    {
        assert!(
            voltage.abs() < 1e-10,
            "finite V(out) at {time:e}: {voltage:e}"
        );
    }
    let voltage = action_voltage(&result, "out");
    assert!(voltage.complete);
    assert_eq!(voltage.points.len(), 1);
    assert_eq!(voltage.points[0].time, 1e-9);
    action_close(voltage.points[0].volt_seconds, 5e-12);
    assert!(voltage.derivatives.is_empty());
    for (&time, &current) in result
        .time
        .iter()
        .zip(result.try_branch_current_waveform_named("l1").unwrap())
    {
        // The 1 ns row is the step's left limit, as ngspice publishes it.
        action_close(current, if time <= 1e-9 { 0.0 } else { 1e-3 });
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn ccvs_nonbinary_startup_preserves_exact_stored_charge() {
    use rspice_core::engine::{SpiceDialect, TransientStartupMode};
    for auxiliary in [false, true] {
        let (c1, c2) = if auxiliary {
            ("IC=.4", "IC=0")
        } else {
            ("", "")
        };
        let deck = Netlist::parse(&format!("Unchanged stored charge\nV1 in 0 DC .4 PWL(0 .4 1n .4 2n .4)\nC1 in 0 2p {c1}\nH1 out 0 V1 3\nC2 out 0 5p {c2}\nR2 out 0 10\n.options GMIN=0\n.save all\n.end\n")).unwrap();
        let result = if auxiliary {
            let mut config =
                rspice_core::SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
            config.convergence_config.gmin_target = 0.0;
            Engine::new(config)
                .run_tran_with_startup_mode_and_abort(
                    &deck,
                    0.5e-9,
                    5e-12,
                    TransientStartupMode::Uic,
                    &NoAbort,
                )
                .unwrap()
        } else {
            ccvs_engine().run_tran(&deck, 0.5e-9, 5e-12).unwrap()
        };
        for trace in result.voltage_impulses.as_ref().unwrap() {
            assert!(
                trace.complete && trace.points.is_empty() && trace.derivatives.is_empty(),
                "{trace:?}"
            );
        }
        for trace in result.current_impulses.as_ref().unwrap() {
            assert!(
                trace.complete && trace.points.is_empty() && trace.derivatives.is_empty(),
                "{trace:?}"
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn current_driven_coupled_winding_preserves_flux_and_finite_decay() {
    for k in [-0.2, 0.2] {
        let deck = Netlist::parse(&format!("Current-driven transformer\nI1 0 out PWL(0 0 1n 0 1n 1m 4n 1m)\nL1 out 0 5n\nL2 secondary 0 20n\nK1 L1 L2 {k}\nR2 secondary 0 10\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n")).unwrap();
        let result = ccvs_engine().run_tran(&deck, 3e-9, 1e-12).unwrap();
        // Secondary linkage is continuous: dI2=-M/L2*dI1. The primary
        // impulse is (L1-M^2/L2)*dI1; finite secondary decay has tau=L2/R2.
        let action = action_voltage(&result, "out");
        assert_eq!(action.points.len(), 1);
        action_close(action.points[0].volt_seconds, 4.8e-12);
        assert!(action_voltage(&result, "secondary").points.is_empty());
        for (i, &time) in result.time.iter().enumerate() {
            // The 1 ns row is the step's left limit, as ngspice publishes it.
            let decay = if time <= 1e-9 {
                0.0
            } else {
                (-(time - 1e-9) / 2e-9).exp()
            };
            let expected_i2 = -k * 0.0005 * decay;
            let current = result.try_branch_current_waveform_named("l2").unwrap()[i];
            assert!(
                (current - expected_i2).abs() < 1e-10,
                "t={time:e}: {current:e} != {expected_i2:e}"
            );
            let voltage = result.try_voltage_waveform_named("out").unwrap()[i];
            assert!(
                (voltage - 0.0001 * decay).abs() < 1e-10,
                "t={time:e}: {voltage:e}"
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn cccs_driven_winding_retains_current_impulse_and_voltage_derivative() {
    let deck = Netlist::parse("Current-action winding\nV1 in 0 PWL(0 0 1n 0 1n 1 2n 1)\nC1 in 0 2p\nF1 0 out V1 -2\nL1 out 0 5n\n.options GMIN=0\n.save all\n.end\n").unwrap();
    let result = ccvs_engine().run_tran(&deck, 2e-9, 5e-12).unwrap();
    assert!(
        result
            .try_voltage_waveform_named("out")
            .unwrap()
            .iter()
            .all(|&v| v == 0.0)
    );
    assert!(
        result
            .try_branch_current_waveform_named("l1")
            .unwrap()
            .iter()
            .all(|&i| i == 0.0)
    );
    let current = action_current(&result, "l1");
    assert_eq!(current.points.len(), 1);
    assert_eq!(current.points[0].time, 1e-9);
    action_close(current.points[0].charge_coulombs, 4e-12);
    let voltage = action_voltage(&result, "out");
    assert!(voltage.points.is_empty());
    assert_eq!(voltage.derivatives.len(), 1);
    assert_eq!(voltage.derivatives[0].time, 1e-9);
    assert_eq!(voltage.derivatives[0].order, 1);
    action_close(voltage.derivatives[0].coefficient, 2e-20);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn current_driven_winding_startup_keeps_authored_flux_and_regular_source_slopes() {
    use rspice_core::engine::{SpiceDialect, TransientStartupMode};
    use rspice_core::numerics::integration::IntegrationMethod;
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        for method in [
            IntegrationMethod::Trapezoidal,
            IntegrationMethod::Gear2,
            IntegrationMethod::TrapGear,
        ] {
            for startup in [
                TransientStartupMode::OperatingPoint,
                TransientStartupMode::Uic,
            ] {
                let initial_flux = if startup == TransientStartupMode::Uic {
                    "IC=-.0002"
                } else {
                    ""
                };
                let deck = Netlist::parse(&format!("Initial winding flux\nI1 0 out DC .00025 PWL(0 .00025 1n .00125 2n .00125)\nR1 out winding 10\nL1 winding 0 5n {initial_flux}\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n")).unwrap();
                let mut config = rspice_core::SimulationConfig {
                    spice_dialect: dialect,
                    integration_method: method,
                    ..Default::default()
                };
                config.convergence_config.gmin_target = 0.0;
                let result = Engine::new(config)
                    .run_tran_with_startup_mode_and_abort(&deck, 2e-9, 5e-12, startup, &NoAbort)
                    .unwrap();
                // t = 0 publishes the operating point, or under UIC the
                // authored initial state with unset nodes at zero; the 1 ns
                // seam publishes its left limit (ngspice 46, Xyce 7.10).
                let (current, winding, out) = if startup == TransientStartupMode::Uic {
                    (-0.0002, 0.0, 0.0)
                } else {
                    (0.00025, 0.0, 0.0025)
                };
                action_close(
                    result.try_branch_current_waveform_named("l1").unwrap()[0],
                    current,
                );
                action_close(
                    result.try_voltage_waveform_named("winding").unwrap()[0],
                    winding,
                );
                action_close(result.try_voltage_waveform_named("out").unwrap()[0], out);
                let seam = result.time.iter().position(|&t| t == 1e-9).unwrap();
                action_close(
                    result.try_voltage_waveform_named("winding").unwrap()[seam],
                    0.005,
                );
                action_close(
                    result.try_voltage_waveform_named("out").unwrap()[seam],
                    0.0175,
                );
                for node in ["out", "winding"] {
                    let trace = action_voltage(&result, node);
                    if startup == TransientStartupMode::Uic {
                        assert_eq!(trace.points.len(), 1, "{dialect:?}/{method:?}: {trace:?}");
                        assert_eq!(trace.points[0].time, 0.0);
                        action_close(trace.points[0].volt_seconds, 2.25e-12);
                    } else {
                        assert!(trace.points.is_empty(), "{dialect:?}/{method:?}: {trace:?}");
                    }
                }
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn xyce_capacitor_ic_preserves_ccvs_startup_transfer() {
    use rspice_core::engine::{SimulationConfig, SpiceDialect, TransientStartupMode};
    let deck = Netlist::parse("Xyce capacitor IC transfer\nV1 in 0 1\nC1 in 0 2p IC=.25\nH1 out 0 V1 3\nL1 out 0 5n IC=.002\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n").unwrap();
    let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
    config.convergence_config.gmin_target = 0.0;
    let result = Engine::new(config)
        .run_tran_with_startup_mode_and_abort(
            &deck,
            1e-9,
            5e-12,
            TransientStartupMode::Uic,
            &NoAbort,
        )
        .unwrap();
    let winding = result.try_branch_current_waveform_named("l1").unwrap();
    // Xyce 7.10 gives I(L1)=1.1 mA after the first transfer. Independently,
    // delta Q=2 pF*(1-.25) V and delta flux=-3 ohms*delta Q=-4.5 pV*s.
    action_close(*winding.last().unwrap(), 0.0011);
    let actions = action_voltage(&result, "out");
    assert!(actions.complete);
    assert_eq!(actions.points.len(), 1);
    assert_eq!(actions.points[0].time, 0.0);
    action_close(actions.points[0].volt_seconds, -4.5e-12);
    action_close(
        action_current(&result, "v1").points[0].charge_coulombs,
        -1.5e-12,
    );
    action_close(
        action_current(&result, "c1").points[0].charge_coulombs,
        1.5e-12,
    );
    for &value in result.try_voltage_waveform_named("out").unwrap() {
        action_close(value, 0.0);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn xyce_capacitor_ic_preserves_differential_charge_and_slope() {
    use rspice_core::engine::{SimulationConfig, SpiceDialect, TransientStartupMode};
    use rspice_core::numerics::integration::IntegrationMethod;
    for (terminals, initial, sign) in [("a b", ".25", 1.0), ("b a", "-.25", -1.0)] {
        for method in [
            IntegrationMethod::Trapezoidal,
            IntegrationMethod::Gear2,
            IntegrationMethod::TrapGear,
        ] {
            let deck = Netlist::parse(&format!("Differential capacitor control\nVref b 0 .125\nV1 a b PWL(0 .25 1n .25 1n 1.25 2n 2.25 3n 2.25)\nC1 {terminals} 2p IC={initial}\nCzero a b 0 IC=.25\nH1 out 0 V1 {}\nL1 out 0 5n\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n", -3.0 * sign)).unwrap();
            let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
            config.integration_method = method;
            config.convergence_config.gmin_target = 0.0;
            let result = Engine::new(config)
                .run_tran_with_startup_mode_and_abort(
                    &deck,
                    3e-9,
                    5e-12,
                    TransientStartupMode::Uic,
                    &NoAbort,
                )
                .unwrap();
            // delta Q=2 pC and I=C*dV/dt=2 mA during the one-ns ramp.
            // H=3 ohms transfers 6 pV*s, then 6 mV, into L=5 nH.
            let current = action_current(&result, "c1");
            assert!(current.complete);
            assert_eq!(current.points.len(), 1, "{current:?}");
            assert_eq!(current.points[0].time, 1e-9);
            action_close(current.points[0].charge_coulombs, sign * 2e-12);
            let voltage = action_voltage(&result, "out");
            assert_eq!(voltage.points.len(), 1, "{voltage:?}");
            action_close(voltage.points[0].volt_seconds, sign * 6e-12);
            let cap = result.try_branch_current_waveform_named("c1").unwrap();
            let zero = result.try_branch_current_waveform_named("czero").unwrap();
            let winding = result.try_branch_current_waveform_named("l1").unwrap();
            let output = result.try_voltage_waveform_named("out").unwrap();
            for (i, &time) in result.time.iter().enumerate() {
                // Each corner row is its left limit, as ngspice and Xyce
                // publish it: the ramp current shows on (1 ns, 2 ns].
                let ramp = time > 1e-9 && time <= 2e-9;
                let expected = if ramp { sign * 0.002 } else { 0.0 };
                assert!(
                    (cap[i] - expected).abs() < 1e-12,
                    "{method:?} at {time:e}: {} != {expected}",
                    cap[i]
                );
                assert!((output[i] - 3.0 * expected).abs() < 3e-12);
                assert_eq!(zero[i], 0.0);
                let expected_l = if time <= 1e-9 {
                    0.0
                } else {
                    sign * (0.0012 + 1.2e6 * (time - 1e-9).min(1e-9))
                };
                assert!(
                    (winding[i] - expected_l).abs() < 1e-11,
                    "{method:?} at {time:e}: {} != {expected_l}",
                    winding[i]
                );
            }
            let zero = action_current(&result, "czero");
            assert!(zero.complete && zero.points.is_empty() && zero.derivatives.is_empty());
        }
    }
}
