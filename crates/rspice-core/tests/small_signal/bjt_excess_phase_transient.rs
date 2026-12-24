//! Public GP excess-phase admission, continuation and invalid-parameter contracts.
//! Independent accuracy oracles also run through the public APIs in physical_dispatch_tests.

use rspice_core::NoAbort;
use rspice_core::engine::{
    CompressionConfig, Engine, SimulationConfig, SpiceDialect, TransientStartupMode,
};
use rspice_core::{Netlist, SimulationError};

fn deck(parameters: &str) -> Netlist {
    Netlist::parse(&format!(
        "GP transient phase\nVC c 0 2\nVB b 0 DC .7 SIN(.7 1u 1G)\nQ1 c b 0 model\n.model model NPN IS=1e-16 BF=100 BR=1 {parameters}\n.options RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 GMIN=0\n.end\n"
    ))
    .unwrap()
}

fn assert_noncausal(error: SimulationError, instance: &str) {
    assert!(
        matches!(error, SimulationError::ParameterDomain(_)),
        "{error}"
    );
    let message = error.to_string();
    assert!(
        message.contains(instance)
            && message.contains("PTF")
            && message.contains("nonnegative causal delay"),
        "{message}"
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_phase_runs_both_polarities_models_dialects_and_startup_modes() {
    for dialect in [
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
        SpiceDialect::BestAvailable,
    ] {
        for model in [
            rspice_core::GpTransientPhaseModel::ExactDelay,
            rspice_core::GpTransientPhaseModel::NgspiceWeil,
        ] {
            let mut config = SimulationConfig::default().with_spice_dialect(dialect);
            config.gp_transient_phase_model = model;
            let engine = Engine::new(config);
            for private in ["", "RB=100 RBM=20 IRB=1e-5 RE=1 RC=2"] {
                for phase in ["90", "21"] {
                    for kind in ["NPN", "PNP"] {
                        let sign = if kind == "PNP" { "-" } else { "" };
                        // Completion and finite waveforms hold at any accuracy
                        // target. RELTOL=1e-5 keeps the exact-delay history
                        // adaptive with a fraction of RELTOL=1e-7's steps.
                        let text = format!(
                            "GP transient phase\nVC c 0 {sign}2\nVB b 0 DC {sign}.7 SIN({sign}.7 {sign}1u 1G)\nQ1 c b 0 model\n.model model {kind} IS=1e-16 BF=100 BR=1 TF=1n PTF={phase} {private}\n.options RELTOL=1e-5 ABSTOL=1e-16 VNTOL=1e-10 GMIN=0\n.end\n"
                        );
                        let source = Netlist::parse(&text).unwrap();
                        for startup in [
                            TransientStartupMode::OperatingPoint,
                            TransientStartupMode::Uic,
                        ] {
                            let result = engine.run_tran_with_startup_mode_and_abort(&source, 2e-9, 4e-12, startup, &NoAbort)
                                .unwrap_or_else(|error| panic!("{dialect:?}/{model:?}/{kind}/{phase}/{private}/{startup:?}: {error}"));
                            assert_eq!(result.time.last(), Some(&2e-9));
                            assert!(
                                result
                                    .voltages
                                    .iter()
                                    .chain(&result.branch_currents)
                                    .flatten()
                                    .all(|value| value.is_finite())
                            );
                        }
                    }
                }
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_phase_support_covers_preflight_checkpoint_compression_and_continuation() {
    use rspice_core::engine::{TransientCheckpoint, TransientCheckpointEncoding};
    let source = deck("TF=1n PTF=21 RB=100 RBM=20 IRB=1e-5");
    for model in [
        rspice_core::GpTransientPhaseModel::ExactDelay,
        rspice_core::GpTransientPhaseModel::NgspiceWeil,
    ] {
        let config = SimulationConfig {
            gp_transient_phase_model: model,
            ..SimulationConfig::default()
        };
        let engine = Engine::new(config);
        assert!(
            engine
                .preflight_transient_checkpoint_with_abort(&source, &rspice_core::NoAbort)
                .unwrap()
                .is_resumable()
        );
        let (full, scheduled) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &source,
                2e-9,
                4e-12,
                TransientStartupMode::OperatingPoint,
                &[1e-9],
                &rspice_core::NoAbort,
            )
            .unwrap();
        assert_eq!(scheduled.len(), 1);
        for encoding in [
            TransientCheckpointEncoding::Packed,
            TransientCheckpointEncoding::Unpacked,
        ] {
            let checkpoint = &scheduled[0].checkpoint;
            let restored =
                TransientCheckpoint::from_bytes(&checkpoint.to_bytes(encoding).unwrap()).unwrap();
            let (resumed, _) = engine
                .run_tran_resume_with_abort(&source, &restored, 2e-9, 4e-12, &rspice_core::NoAbort)
                .unwrap();
            let seam = full
                .time
                .iter()
                .position(|time| *time == checkpoint.time)
                .unwrap();
            assert_eq!(resumed.time, full.time[seam..]);
            for (actual, expected) in resumed
                .voltages
                .iter()
                .chain(&resumed.branch_currents)
                .zip(full.voltages.iter().chain(&full.branch_currents))
            {
                assert_eq!(actual, &expected[seam..]);
            }
        }
        let (first, checkpoint) = engine
            .run_tran_checkpointed_with_abort(&source, 1e-9, 4e-12, &rspice_core::NoAbort)
            .unwrap();
        let checkpoint = checkpoint.into_checkpoint().unwrap();
        let (continued, final_checkpoint) = engine
            .run_tran_resume_with_abort(&source, &checkpoint, 2e-9, 4e-12, &rspice_core::NoAbort)
            .unwrap();
        let final_checkpoint = final_checkpoint.into_checkpoint().unwrap();
        assert_eq!(continued.time.first(), first.time.last());
        assert_eq!(final_checkpoint.time, 2e-9);
        let compressed = engine
            .run_tran_compressed_with_startup_mode_and_abort(
                &source,
                2e-9,
                4e-12,
                rspice_core::engine::TransientStartupMode::OperatingPoint,
                CompressionConfig::default(),
                &rspice_core::NoAbort,
            )
            .unwrap();
        assert_eq!(compressed.time.last(), Some(&2e-9));
        compressed.validate().unwrap();
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_noncausal_phase_refuses_before_startup_and_checkpoint_publication() {
    let source = deck("TF=1n PTF=-21");
    for model in [
        rspice_core::GpTransientPhaseModel::ExactDelay,
        rspice_core::GpTransientPhaseModel::NgspiceWeil,
    ] {
        let engine = Engine::new(SimulationConfig {
            gp_transient_phase_model: model,
            ..SimulationConfig::default()
        });
        assert_noncausal(
            engine
                .preflight_transient_checkpoint_with_abort(&source, &rspice_core::NoAbort)
                .unwrap_err(),
            "Q1",
        );
        assert_noncausal(
            engine
                .run_tran_checkpointed_with_abort(&source, 2e-9, 4e-12, &rspice_core::NoAbort)
                .unwrap_err(),
            "Q1",
        );
        for startup in [
            TransientStartupMode::OperatingPoint,
            TransientStartupMode::Uic,
        ] {
            assert_noncausal(
                engine
                    .run_tran_with_startup_mode_and_abort(&source, 2e-9, 4e-12, startup, &NoAbort)
                    .unwrap_err(),
                "Q1",
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_zero_phase_preserves_transient_and_checkpoint_behavior() {
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice));
    for private in ["", "RB=100 RBM=20 IRB=1e-5 RE=1 RC=2"] {
        for (base, disabled) in [("TF=1n", "TF=1n PTF=-0"), ("TF=0", "TF=0 PTF=90")] {
            let a = deck(&format!("{base} {private}"));
            let b = deck(&format!("{disabled} {private}"));
            assert!(
                engine
                    .preflight_transient_checkpoint_with_abort(&b, &rspice_core::NoAbort)
                    .unwrap()
                    .is_resumable()
            );
            let a = engine.run_tran(&a, 2e-9, 4e-12).unwrap();
            let (b, checkpoint) = engine
                .run_tran_checkpointed_with_abort(&b, 2e-9, 4e-12, &rspice_core::NoAbort)
                .unwrap();
            let checkpoint = checkpoint.into_checkpoint().unwrap();
            assert_eq!(a.time, b.time);
            assert_eq!(a.voltages, b.voltages);
            assert_eq!(a.branch_currents, b.branch_currents);
            assert_eq!(checkpoint.time, 2e-9);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_unused_phase_model_does_not_block_an_unaffected_circuit() {
    let source = Netlist::parse(
        "unused phase model\nV1 in 0 1\nR1 in 0 1k\n.model unused NPN TF=1n PTF=90\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    assert!(
        engine
            .preflight_transient_checkpoint_with_abort(&source, &rspice_core::NoAbort)
            .unwrap()
            .is_resumable()
    );
    engine.run_tran(&source, 1e-9, 1e-10).unwrap();
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_hierarchical_noncausal_phase_names_the_elaborated_instance() {
    let source = Netlist::parse(
        "hierarchical phase\nVC c 0 2\nVB b 0 .7\nXstage c b stage\n.subckt stage c b\nQphase c b 0 local\n.model local NPN TF=1n PTF=-21\n.ends\n.end\n",
    ).unwrap();
    let engine = Engine::default();
    let error = engine.run_tran(&source, 1e-9, 1e-10).unwrap_err();
    assert!(
        error
            .to_string()
            .to_ascii_lowercase()
            .contains("xstage.qphase")
    );
    assert_noncausal(error, "PTF");
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_exact_transport_refines_toward_the_independent_delayed_exponential() {
    for dialect in [
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
        SpiceDialect::BestAvailable,
    ] {
        let vt = match dialect {
            SpiceDialect::Ngspice => 1.380_648_52e-23 * 300.15 / 1.602_176_620_8e-19,
            SpiceDialect::Xyce => 1.380_622_6e-23 * 300.15 / 1.602_191_8e-19,
            SpiceDialect::BestAvailable => 1.380_649e-23 * 300.15 / 1.602_176_634e-19,
        };
        for (kind, polarity) in [("NPN", 1.0), ("PNP", -1.0)] {
            let source = Netlist::parse(&format!(
                "Independent delayed transport\nVC c 0 {}\nVB b 0 SIN({} {} 1G)\nQ1 c b 0 model\n.model model {kind} IS=1e-16 BF=100 BR=1 TF=1n PTF=57.29577951308232 TNOM=27\n.options TEMP=27 GMIN=0 RELTOL=.01 ABSTOL=1e-15 VNTOL=1e-9\n.end\n",
                polarity*2.0,polarity*0.6,polarity*0.01,
            )).unwrap();
            let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
            let mut errors = Vec::new();
            for step in [8e-11, 8e-12] {
                let result = engine.run_tran(&source, 4.37e-9, step).unwrap();
                let collector = result.try_branch_current_waveform_named("vc").unwrap();
                let mut error = 0.0_f64;
                for (&time, &actual) in result.time.iter().zip(collector) {
                    let base = 0.6 + 0.01 * (std::f64::consts::TAU * 1e9 * time).sin();
                    let delayed_base =
                        0.6 + 0.01 * (std::f64::consts::TAU * 1e9 * (time - 1e-9).max(0.0)).sin();
                    // QB=1, no parasitic resistance or collector charge. TF
                    // stores charge at the ideal-clamped base; only forward
                    // collector transport is delayed. Reverse transport is
                    // instantaneous and BR=1 contributes the second term.
                    let expected = -polarity
                        * (1e-16 * (delayed_base / vt).exp_m1()
                            - 2e-16 * ((base - 2.0) / vt).exp_m1());
                    error = error.max((actual - expected).abs());
                }
                errors.push(error);
            }
            assert!(errors[1] < 1e-9, "{dialect:?}/{kind}: {errors:?}");
            assert!(
                errors[1] < errors[0] * 0.6,
                "refinement did not improve {dialect:?}/{kind}: {errors:?}"
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_phase_preserves_nominal_delay_at_temperature_with_area_and_multiplicity() {
    use rspice_core::GpTransientPhaseModel::{ExactDelay, NgspiceWeil};
    for dialect in [
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
        SpiceDialect::BestAvailable,
    ] {
        let k_over_q = match dialect {
            SpiceDialect::Ngspice => 1.380_648_52e-23 / 1.602_176_620_8e-19,
            SpiceDialect::Xyce => 1.380_622_6e-23 / 1.602_191_8e-19,
            SpiceDialect::BestAvailable => 1.380_649e-23 / 1.602_176_634e-19,
        };
        // TTF1 is a native ngspice extension; Xyce correctly rejects it.
        let tf_temperature = if dialect == SpiceDialect::Xyce {
            ""
        } else {
            "TTF1=.001"
        };
        for model in [ExactDelay, NgspiceWeil] {
            let reltol = if model == ExactDelay { 1e-6 } else { 1e-9 };
            for (temperature, area, multiplier) in [(-40.0, 0.2, 3.0), (125.0, 2.0, 0.5)] {
                for (kind, polarity) in [("NPN", 1.0), ("PNP", -1.0)] {
                    let source = Netlist::parse(&format!(
                        "Temperature and scaled phase\nVC c 0 {}\nVB b 0 SIN({} {} 1G)\nVE e 0 0\nQ1 c b e model AREA={area} M={multiplier}\n.model model {kind} IS=1e-16 EG=0 XTI=0 BF=100 BR=1 TF=1n {tf_temperature} PTF=57.29577951308232 TNOM=27\n.options TEMP={temperature} GMIN=0 RELTOL={reltol} ABSTOL=1e-18 VNTOL=1e-10\n.end\n",
                        polarity * 2.0, polarity * 0.6, polarity * 0.01,
                    )).unwrap();
                    let mut config = SimulationConfig {
                        gp_transient_phase_model: model,
                        // A discrete filter's oracle is grid-specific. Use a
                        // deterministic grid, as in the recorded ngspice tests,
                        // while the exact-delay oracle exercises adaptation.
                        locked_time_grid: (model == NgspiceWeil).then(|| {
                            let mut times: Vec<_> =
                                (0..=1092).map(|i| f64::from(i) * 4e-12).collect();
                            times.push(4.37e-9);
                            std::sync::Arc::new(times)
                        }),
                        ..SimulationConfig::default().with_spice_dialect(dialect)
                    };
                    // GMIN=0 disables junction leakage; this independent
                    // isolated-device oracle also excludes the distinct
                    // numerical nodal/continuation conditioning floor.
                    config.convergence_config.gmin_target = 0.0;
                    let engine = Engine::new(config);
                    let result = engine.run_tran(&source, 4.37e-9, 8e-12)
                        .unwrap_or_else(|error| panic!("{dialect:?}/{model:?}/{kind}/T={temperature}/AREA={area}/M={multiplier}: {error}"));
                    let collector = result.try_branch_current_waveform_named("vc").unwrap();
                    let base_current = result.try_branch_current_waveform_named("vb").unwrap();
                    let emitter = result.try_branch_current_waveform_named("ve").unwrap();
                    let vt = k_over_q * (temperature + 273.15);
                    let saturation = area * multiplier * 1e-16;
                    let forward = |time: f64| {
                        let base = 0.6 + 0.01 * (std::f64::consts::TAU * 1e9 * time).sin();
                        saturation * (base / vt).exp_m1()
                    };
                    let mut previous_time = 0.0;
                    let mut previous_step = 0.0;
                    let mut previous = forward(0.0);
                    let mut older = previous;
                    let mut error = 0.0_f64;
                    let mut peak = 0.0_f64;
                    let mut worst = (0.0, 0.0, 0.0);
                    let mut base_error = 0.0_f64;
                    let mut base_peak = 0.0_f64;
                    for (index, &time) in result.time.iter().enumerate() {
                        // EG=XTI=0 isolates the independently known thermal
                        // voltage and AREA*M current scaling. TTF1 changes
                        // diffusion charge, but the phase delay remains 1 ns.
                        let delayed = if model == ExactDelay {
                            forward((time - 1e-9).max(0.0))
                        } else if index == 0 {
                            previous
                        } else {
                            // ngspice 46 bjtload.c:593-612, evaluated from
                            // the observed accepted grid, without core helpers.
                            let step = time - previous_time;
                            let ratio = if previous_step == 0.0 {
                                1.0
                            } else {
                                step / previous_step
                            };
                            let a = step / 1e-9;
                            let next = (previous * (1.0 + ratio + 3.0 * a) - older * ratio
                                + forward(time) * 3.0 * a * a)
                                / (1.0 + 3.0 * a + 3.0 * a * a);
                            older = previous;
                            previous = next;
                            previous_time = time;
                            previous_step = step;
                            next
                        };
                        let base = 0.6 + 0.01 * (std::f64::consts::TAU * 1e9 * time).sin();
                        // GP uses a cubic reverse-junction continuation.
                        // ngspice bjttemp.c:168-201 also applies the default
                        // AREAB=AREA factor a second time to common-IS BC
                        // current. QSPICE and Xyce's common-IS law use AREA*M
                        // once: QSPICE's BC transport at AREA=2 is twice its
                        // AREA=1 value, 0.2587072874 A against 0.1293536437 A.
                        let cubic = 1.0 + (3.0 * vt / ((base - 2.0) * std::f64::consts::E)).powi(3);
                        let reverse = match dialect {
                            SpiceDialect::Xyce => -saturation,
                            SpiceDialect::Ngspice => -saturation * area * cubic,
                            SpiceDialect::BestAvailable => -saturation * cubic,
                        };
                        let expected = -polarity * (delayed - 2.0 * reverse);
                        if index != 0 {
                            let tf = if dialect == SpiceDialect::Xyce {
                                1e-9
                            } else {
                                1e-9 * (1.0 + 0.001 * (temperature - 27.0))
                            };
                            let rate = 0.01
                                * std::f64::consts::TAU
                                * 1e9
                                * (std::f64::consts::TAU * 1e9 * time).cos();
                            let expected_base = -polarity
                                * (forward(time) / 100.0
                                    + reverse
                                    + tf * saturation * (base / vt).exp() / vt * rate);
                            base_error =
                                base_error.max((base_current[index] - expected_base).abs());
                            base_peak = base_peak.max(expected_base.abs());
                        }
                        if (collector[index] - expected).abs() > error {
                            error = (collector[index] - expected).abs();
                            worst = (time, collector[index], expected);
                        }
                        peak = peak.max(expected.abs());
                        // Match the authored solver budget, including the
                        // startup charge-rate recovery at tiny lead currents.
                        assert!(
                            (collector[index] + base_current[index] + emitter[index]).abs()
                                < 1e-18
                                    + reltol
                                        * (collector[index].abs()
                                            + base_current[index].abs()
                                            + emitter[index].abs()),
                            "{dialect:?}/{model:?}/{kind}/T={temperature}/t={time:e}: terminal KCL {}, {}, {}",
                            collector[index],
                            base_current[index],
                            emitter[index]
                        );
                    }
                    let relative_bound = if model == ExactDelay { 5e-4 } else { 1e-9 };
                    assert!(
                        error < 1e-17 + peak * relative_bound,
                        "{dialect:?}/{model:?}/{kind}/T={temperature}/AREA={area}/M={multiplier}: error={error:e}, peak={peak:e}, worst={worst:?}"
                    );
                    // Includes first-order startup/restart intervals. A stale
                    // OneStep residual across hybrid Gear2 intervals previously
                    // introduced mA-scale ringing and eventual step collapse.
                    assert!(
                        base_error < 1e-15 + 0.02 * base_peak,
                        "{dialect:?}/{model:?}/{kind}/T={temperature}: base charge-rate error={base_error:e}, peak={base_peak:e}"
                    );
                }
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_phase_cancellation_does_not_contaminate_a_later_run() {
    use rspice_core::abort_signal::CountingAbort;
    let source = deck("TF=1n PTF=21 RB=100 RBM=20 IRB=1e-5");
    for model in [
        rspice_core::GpTransientPhaseModel::ExactDelay,
        rspice_core::GpTransientPhaseModel::NgspiceWeil,
    ] {
        let engine = Engine::new(SimulationConfig {
            gp_transient_phase_model: model,
            ..SimulationConfig::default()
        });
        let baseline = engine.run_tran(&source, 2e-9, 4e-12).unwrap();
        let abort = CountingAbort::new(500);
        assert!(matches!(
            engine.run_tran_with_abort(&source, 2e-9, 4e-12, &abort),
            Err(SimulationError::Aborted)
        ));
        assert_eq!(abort.observed_at(), Some(501));
        assert_eq!(abort.polls_after_abort(), 0);
        let after = engine.run_tran(&source, 2e-9, 4e-12).unwrap();
        assert_eq!(baseline.time, after.time);
        assert_eq!(baseline.voltages, after.voltages);
        assert_eq!(baseline.branch_currents, after.branch_currents);
    }
}

/// A delay no double can add to a clock past zero is no delay: the collector
/// follows the base through the transport equation. Every event it carries
/// arrives less than one minimum step after the point that launched it, lands
/// one minimum step on, and passes nothing on.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_delay_shorter_than_the_minimum_step_runs_as_no_delay() {
    let source = deck("TF=1n PTF=1e-200");
    for model in [
        rspice_core::GpTransientPhaseModel::ExactDelay,
        rspice_core::GpTransientPhaseModel::NgspiceWeil,
    ] {
        let engine = Engine::new(SimulationConfig {
            gp_transient_phase_model: model,
            ..SimulationConfig::default()
        });
        let result = engine.run_tran(&source, 2e-9, 4e-12).unwrap();
        assert_eq!(result.time.last(), Some(&2e-9));
        let base = result.try_voltage_waveform_named("b").unwrap();
        let collector = result.try_branch_current_waveform_named("vc").unwrap();
        // IC = IS*(exp(VBE/VT) - 1) apart from the reverse leakage of IS.
        let transport = |base: f64| base / (8.617_333_262e-5 * 300.15);
        for (row, (&base_voltage, &current)) in base.iter().zip(collector).enumerate() {
            let expected = collector[0] * (transport(base_voltage) - transport(base[0])).exp();
            assert!(
                (current - expected).abs() <= 1e-6 * expected.abs(),
                "{model:?} at {:e} s: {current:e} against {expected:e}",
                result.time[row]
            );
        }
    }
}

/// An event that reaches a collector disturbs the whole circuit, the
/// transistor's own base included, and the base passes it to the collector
/// again one delay later. What it carries shrinks each time, and once it is
/// below the tolerance the stored current is held to, it ends. A collector
/// node without charge, or one behind a quasi-saturation resistance, never
/// smoothed the event into one that needs no timepoint, and the run landed on
/// every multiple of the delay up to its end.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_delayed_events_end_once_they_carry_nothing() {
    let (corner, stop) = (2e-9, 200e-9);
    let tf = 2.2e-10;
    let run = |parameters: &str| {
        let source = Netlist::parse(&format!(
            "Delayed events\nVCC v 0 3\nRC v c 275\nRB i b 10k\n\
             VI i 0 PWL(0 10.9 {corner:e} 10.9 2.5n -9.1)\nQ1 c b 0 model\n\
             .model model NPN IS=8.5e-15 BF=234 VAF=124 IKF=.15 BR=4 RB=10 RC=.5 CJE=4.5p\n\
             + TF={tf:e} XTF=5 ITF=.1 VTF=5 {parameters}\n.end\n"
        ))
        .unwrap();
        Engine::default().run_tran(&source, stop, 1e-9).unwrap()
    };
    for collector in [
        "",
        "CJC=3.5p TR=.2u RCO=5 VO=2 GAMMA=4e-9",
        "RCO=5 VO=2 GAMMA=4e-9",
    ] {
        let instantaneous = run(collector).time.len();
        for phase in [30.0_f64, 0.001] {
            let delayed = run(&format!("{collector} PTF={phase}")).time.len();
            let echoes = (stop - corner) / (30.0_f64.to_radians() * tf);
            assert!(
                (delayed as f64) < instantaneous as f64 + 0.5 * echoes,
                "{collector} PTF={phase}: {delayed} points, {instantaneous} without a delay"
            );
        }
    }
}

/// Two transistors whose base steps reach their collectors at one instant,
/// through delays that differ. Each arrival is the sum of its own corner and
/// delay, and the two sums round to clocks one or a few units in the last
/// place apart, closer than any interval the solver can take. Each delayed
/// current holds the value before its step up to that instant and the value
/// after its step from it, and a run resumed on either side of it repeats the
/// uninterrupted one bit for bit.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_different_delays_that_arrive_together_land_on_one_point() {
    let (stop, step) = (5e-9, 2e-11);
    for (first, second, corner) in [
        ((80.0_f64, 1e-9), (45.0_f64, 0.5e-9), 0.7e-9),
        ((90.0, 1.1e-9), (30.0, 0.7e-9), 0.3e-9),
        ((33.0, 2e-9), (70.0, 0.123e-9), 1.1e-9),
        ((60.0, 1.3e-9), (50.0, 0.9e-9), 0.6e-9),
    ] {
        let delay = |(phase, tf): (f64, f64)| phase.to_radians() * tf;
        let arrival = corner + delay(first);
        let other = arrival - delay(second);
        let source = Netlist::parse(&format!(
            "Coincident arrivals\nVC1 c1 0 2\nVC2 c2 0 2\n\
             VB1 b1 0 PWL(0 .6 {corner:e} .6 {corner:e} .7)\n\
             VB2 b2 0 PWL(0 .6 {other:e} .6 {other:e} .7)\n\
             Q1 c1 b1 0 one\nQ2 c2 b2 0 two\n\
             .model one NPN IS=1e-16 BF=100 PTF={} TF={:e}\n\
             .model two NPN IS=1e-16 BF=100 PTF={} TF={:e}\n\
             .options GMIN=0\n.end\n",
            first.0, first.1, second.0, second.1
        ))
        .unwrap();
        let engine = Engine::default();
        let (full, scheduled) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &source,
                stop,
                step,
                TransientStartupMode::OperatingPoint,
                &[arrival - 1e-10, arrival + 1e-10],
                &NoAbort,
            )
            .unwrap();
        let resolved = 8.0 * f64::EPSILON * arrival;
        let landing = full
            .time
            .iter()
            .position(|time| (time - arrival).abs() <= resolved)
            .expect("the arrivals have a point");
        assert!(full.time[landing + 1] - arrival > resolved, "one point");
        for name in ["vc1", "vc2"] {
            let current = full.try_branch_current_waveform_named(name).unwrap();
            let (before, after) = (current[0], *current.last().unwrap());
            assert!(after < 10.0 * before, "{name} steps");
            for (row, &value) in current.iter().enumerate() {
                let expected = if row <= landing { before } else { after };
                assert!(
                    (value - expected).abs() <= 1e-3 * expected.abs(),
                    "{name} at {:e}: {value:e} against {expected:e}",
                    full.time[row]
                );
            }
        }
        assert_eq!(scheduled.len(), 2);
        for point in &scheduled {
            let (resumed, _) = engine
                .run_tran_resume_with_abort(&source, &point.checkpoint, stop, step, &NoAbort)
                .unwrap();
            let seam = full
                .time
                .iter()
                .position(|time| *time == point.checkpoint.time)
                .unwrap();
            assert_eq!(resumed.time, full.time[seam..]);
            for (actual, expected) in resumed
                .voltages
                .iter()
                .chain(&resumed.branch_currents)
                .zip(full.voltages.iter().chain(&full.branch_currents))
            {
                assert_eq!(actual, &expected[seam..]);
            }
        }
    }
}

/// Every event a transistor's delayed current causes passes on through the
/// circuit, so with two delays the clocks `t + d1 + d2` and `t + d2 + d1` are
/// one instant for every pair that differs. A cascade of two stages runs over
/// a grid of such pairs.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn gp_cascaded_stages_run_with_any_pair_of_delays() {
    let engine = Engine::default();
    for first in [20.0, 45.0, 80.0] {
        for (second, tf) in [(15.0, 0.123e-9), (45.0, 0.5e-9), (90.0, 0.5e-9)] {
            let source = Netlist::parse(&format!(
                "Cascaded delays\nVC v 0 5\nVI i 0 PULSE(0 5 .1n .1n .1n 1n 2n)\n\
                 RI i b1 1k\nR1 v b2 1k\nQ1 b2 b1 0 one\nR2 v o 1k\nQ2 o b2 0 two\n\
                 .model one NPN IS=5e-15 BF=200 RB=50 CJC=1p CJE=2p TF=.2n PTF={first}\n\
                 .model two NPN IS=1e-14 BF=200 RB=20 CJC=1p CJE=2p TF={tf:e} PTF={second}\n\
                 .end\n"
            ))
            .unwrap();
            let result = engine
                .run_tran(&source, 2.5e-9, 5e-11)
                .unwrap_or_else(|error| {
                    panic!("PTF {first} beside PTF {second} at TF {tf:e}: {error}")
                });
            assert_eq!(result.time.last(), Some(&2.5e-9));
        }
    }
}
