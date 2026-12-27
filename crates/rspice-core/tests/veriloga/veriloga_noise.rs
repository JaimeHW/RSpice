//! Verilog-A noise sources in .noise analysis.
//!
//! white_noise()/flicker_noise() terms in contributions are extracted at
//! compile time (with amplitude-squared scaling and guard gating), their
//! PSDs evaluate at the operating point, and the noise engine injects
//! them like built-in device sources. Pins are closed-form:
//!
//!   - a Verilog-A resistor declaring white_noise(4kT/r) must match the
//!     native resistor's thermal output noise exactly,
//!   - a bare flicker source into a noiseless load follows S·R²/f^exp,
//!   - scale factors square into the PSD, disabled guards remove it,
//!   - series voltage noise (potential contribution) reaches the output
//!     through the branch-equation row.

use crate::model_outcome::RunWithOutcome;
use rspice_core::analysis::NoiseContributionProbe;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;
use rspice_core::{ModelFinishPoint, NoAbort, SimulationOutcome};
use std::io::Write;

const K_BOLTZMANN: f64 = 1.380649e-23;
const T_NOM: f64 = 300.15;

#[test]
fn noise_finish_preserves_ordered_results_and_final_step_for_both_outputs() {
    for digital in ["", "integer d; initial d=0;"] {
        check_finish_noise(digital);
    }
}

fn check_finish_noise(digital: &str) {
    let model = write_model(
        "accepted_finish_noise.va",
        &format!(
            r#"`timescale 1ns/1ps

module finish_noise(p,n);
inout p,n; electrical p,n;
parameter integer finish_op=0, finish_early=1;
real count;
{digital}
analog begin
    @(initial_step("noise")) begin count=1; if (finish_op) $finish(1); end
    @(final_step("noise")) begin count=count+1; $finish(2); end
    if (finish_early && analysis("noise") && !analysis("static") && count==1) $finish(1);
    I(p,n)<+1e-3*V(p,n);
    I(p,n)<+white_noise(count*1e-18,"finish_source");
end
endmodule"#
        ),
    );
    let quiet = write_model("accepted_finish_qres.va", QUIET_RES);
    let frequencies = [
        10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1e3, 2e3, 5e3, 1e4, 1e5, 5e5, 1e6,
    ];
    for (finish_op, finish_early) in [(true, false), (false, true), (false, false)] {
        let deck = Netlist::parse(&format!(
            "* Accepted noise finish\nVREF in 0 DC 0 AC 1\nXLINK in out qres r=1k\nX1 out 0 finish_noise finish_op={} finish_early={}\n.va \"{quiet}\" qres\n.va \"{model}\" finish_noise\n.end\n",
            usize::from(finish_op), usize::from(finish_early),
        )).unwrap();
        for workers in [1, 4] {
            let mut config = SimulationConfig::default();
            config.resource_limits.max_parallel_workers = workers;
            let engine = Engine::new(config);
            let ordinary = engine
                .run_with_outcome(&NoAbort, |engine, signal| {
                    engine.run_noise_named_with_input_source_and_abort(
                        &deck,
                        "out",
                        None,
                        "VREF",
                        &frequencies,
                        T_NOM,
                        signal,
                    )
                })
                .expect("noise finish is normal completion");
            let port = engine
                .run_with_outcome(&NoAbort, |engine, signal| {
                    engine.run_port_noise_correlation_with_abort(
                        &deck,
                        &["VREF".into()],
                        &frequencies,
                        T_NOM,
                        signal,
                    )
                })
                .expect("port noise finish is normal completion");
            let SimulationOutcome::Finished {
                result: ordinary,
                finish,
            } = ordinary
            else {
                panic!("ordinary noise finish was discarded");
            };
            let SimulationOutcome::Finished {
                result: port,
                finish: port_finish,
            } = port
            else {
                panic!("port noise finish was discarded");
            };
            assert_eq!(finish, port_finish);
            if finish_op {
                assert!(ordinary.is_none() && port.is_none());
                assert_eq!(finish.point, ModelFinishPoint::OperatingPoint);
                assert_eq!(finish.diagnostic_level, 1);
                continue;
            }
            let ordinary = ordinary.unwrap();
            let port = port.unwrap();
            let count = if finish_early { 1 } else { frequencies.len() };
            assert_eq!(ordinary.len(), count);
            assert_eq!(port.len(), count);
            assert_eq!(finish.diagnostic_level, if finish_early { 1 } else { 2 });
            assert_eq!(
                finish.point,
                ModelFinishPoint::Frequency {
                    frequency: frequencies[count - 1]
                }
            );
            for (index, (ordinary, port)) in ordinary.iter().zip(&port).enumerate() {
                assert_eq!(ordinary.frequency, frequencies[index]);
                assert_eq!(port.frequency, frequencies[index]);
                let psd = if index + 1 == count { 2e-18 } else { 1e-18 };
                let expected_output = psd / 4e-6;
                let expected_port = psd / 4.0;
                assert!(
                    (ordinary.output_noise_density - expected_output).abs()
                        < expected_output * 1e-10
                );
                assert!((ordinary.input_gain_squared - 0.25).abs() < 1e-12);
                assert!(
                    (ordinary.input_referred_density - expected_output * 4.0).abs()
                        < expected_output * 1e-9
                );
                assert!(
                    (port.current_correlation[0][0].re - expected_port).abs()
                        < expected_port * 1e-10
                );
                assert!(port.current_correlation[0][0].im.abs() < 1e-30);
            }
        }
    }
    let _ = std::fs::remove_file(model);
    let _ = std::fs::remove_file(quiet);
}

/// Write a .va model to a temp file and return its path (forward slashes
/// so the netlist parser keeps it intact)
fn write_model(name: &str, source: &str) -> String {
    let dir = std::env::temp_dir().join("rspice_va_noise_tests");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(name);
    let mut file = std::fs::File::create(&path).expect("create model file");
    file.write_all(source.as_bytes()).expect("write model");
    path.display().to_string().replace('\\', "/")
}

/// Output noise density (V²/Hz) at the named node for each frequency
fn output_noise(deck: &str, node: &str, frequencies: &[f64]) -> Vec<f64> {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let dc = engine.run_dc_op(&netlist).expect("dc op");
    let node_idx = dc
        .node_names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} in {:?}", dc.node_names));
    engine
        .run_noise_ports_with_abort(&netlist, node_idx, None, frequencies, T_NOM, &NoAbort)
        .expect("noise analysis")
        .iter()
        .map(|r| r.output_noise_density)
        .collect()
}

const NOISY_RES: &str = r#"
`include "disciplines.vams"
module nres(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1000.0 from (0:inf);
    analog begin
        I(p, n) <+ V(p, n) / r + white_noise(4.0 * 1.380649e-23 * $temperature / r, "thermal");
    end
endmodule
"#;

const QUIET_RES: &str = r#"
`include "disciplines.vams"
module qres(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1000.0 from (0:inf);
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#;

#[test]
fn noise_initial_step_initializes_the_committed_psd_for_every_frequency() {
    let model = write_model(
        "initial_step_noise.va",
        r#"
`include "disciplines.vams"
module va_noise_initial_step(p, n);
    inout p, n;
    electrical p, n;
    real density;
    analog begin
        @(initial_step("noise")) density = density + 4.0e-18;
        I(p, n) <+ white_noise(density, "initialized");
    end
endmodule
"#,
    );
    let frequencies = [
        10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1.0e3, 1.0e4, 1.0e5, 1.0e6,
    ];
    let observed = output_noise(
        &format!(
            "* noise initial-step lifecycle\n\
             R1 out 0 1k\n\
             X1 out 0 va_noise_initial_step\n\
             .va \"{model}\" va_noise_initial_step\n\
             .end\n"
        ),
        "out",
        &frequencies,
    );
    let expected = 4.0e-18 * 1.0e6 + 4.0 * K_BOLTZMANN * T_NOM * 1.0e3;
    for (frequency, density) in frequencies.into_iter().zip(observed) {
        assert!(
            ((density - expected) / expected).abs() < 1.0e-12,
            "noise initial_step state was not retained at {frequency} Hz: {density:.16e}"
        );
    }

    let port_deck = Netlist::parse(&format!(
        "* port-noise initial-step lifecycle\n\
         VPORT out 0 0\n\
         X1 out 0 va_noise_initial_step\n\
         .va \"{model}\" va_noise_initial_step\n\
         .end\n"
    ))
    .expect("port-noise lifecycle deck parses");
    let port_results = Engine::default()
        .run_port_noise_correlation_with_abort(
            &port_deck,
            &["VPORT".to_owned()],
            &frequencies,
            T_NOM,
            &rspice_core::NoAbort,
        )
        .expect("port-noise lifecycle run");
    for result in port_results {
        let density = result.current_correlation[0][0];
        assert_eq!(density.im, 0.0);
        assert!(
            ((density.re - 4.0e-18) / 4.0e-18).abs() < 1.0e-12,
            "port-noise initial_step state was not retained at {} Hz: {density}",
            result.frequency
        );
    }
}

#[test]
fn noise_final_step_marks_only_the_global_final_frequency() {
    let model = write_model(
        "final_step_noise.va",
        r#"
`include "disciplines.vams"
module va_noise_final_step(p, n);
    inout p, n;
    electrical p, n;
    real count;
    analog begin
        @(initial_step("noise")) count = count + 1.0;
        @(final_step("noise")) count = count + 1.0;
        I(p, n) <+ count * 1.0e-3 * V(p, n);
        I(p, n) <+ ddt(count * 1.0e-9 * V(p, n));
        I(p, n) <+ white_noise(count * 4.0e-18, "lifecycle");
        if (count > 1.5)
            I(p, n) <+ white_noise(8.0e-18, "final_only");
    end
endmodule
"#,
    );
    let quiet = write_model("final_step_qres.va", QUIET_RES);
    let frequencies = [
        10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1.0e3, 2.0e3, 5.0e3, 1.0e4, 1.0e5, 5.0e5, 1.0e6,
    ];
    let ordinary_deck = Netlist::parse(&format!(
        "* ordinary noise final-step lifecycle\n\
         VREF in 0 DC 0 AC 1\n\
         XLINK in out qres r=1k\n\
         X1 out 0 va_noise_final_step\n\
         .va \"{quiet}\" qres\n\
         .va \"{model}\" va_noise_final_step\n\
         .end\n"
    ))
    .expect("ordinary final-step deck parses");

    let ordinary_run = |workers| {
        let mut config = SimulationConfig::default();
        config.resource_limits.max_parallel_workers = workers;
        Engine::new(config)
            .run_noise_named_with_input_source_and_abort(
                &ordinary_deck,
                "out",
                None,
                "VREF",
                &frequencies,
                T_NOM,
                &NoAbort,
            )
            .expect("ordinary final-step noise runs")
    };
    let serial = ordinary_run(1);
    let chunk_parallel = ordinary_run(4);
    assert_eq!(serial.len(), frequencies.len());
    assert_eq!(chunk_parallel.len(), frequencies.len());
    let final_only_probe =
        NoiseContributionProbe::parse("DNO(X1, final_only)").expect("final-only DNO parses");
    let expected_catalog = serial[0].contribution_catalog.clone();
    assert!(
        expected_catalog.iter().any(|identity| {
            identity.device.eq_ignore_ascii_case("X1")
                && identity
                    .mechanism
                    .as_deref()
                    .is_some_and(|mechanism| mechanism.eq_ignore_ascii_case("final_only"))
        }),
        "activation-independent catalog omits final-only Verilog-A mechanism: {expected_catalog:?}"
    );
    for (index, (serial_point, parallel_point)) in serial.iter().zip(&chunk_parallel).enumerate() {
        assert_eq!(
            serial_point.contribution_catalog, expected_catalog,
            "ordinary-noise catalog changed at serial index {index}"
        );
        assert_eq!(
            parallel_point.contribution_catalog, expected_catalog,
            "ordinary-noise catalog changed at chunk-parallel index {index}"
        );
        assert_eq!(
            serial_point.output_noise_density.to_bits(),
            parallel_point.output_noise_density.to_bits(),
            "ordinary noise differs between serial and chunk-parallel index {index}"
        );
        let count = if index + 1 == frequencies.len() {
            2.0
        } else {
            1.0
        };
        let final_only_psd = if index + 1 == frequencies.len() {
            8.0e-18
        } else {
            0.0
        };
        let real_y = (1.0 + count) * 1.0e-3;
        let imag_y = 2.0 * std::f64::consts::PI * frequencies[index] * count * 1.0e-9;
        let transfer_denominator = real_y * real_y + imag_y * imag_y;
        let expected = (count * 4.0e-18 + final_only_psd) / transfer_denominator;
        let expected_final_only = final_only_psd / transfer_denominator;
        let observed_final_only = serial_point
            .contribution(&final_only_probe)
            .expect("cataloged final-only contribution resolves");
        assert!(
            (observed_final_only - expected_final_only).abs()
                <= 1.0e-10 * expected_final_only.max(f64::MIN_POSITIVE),
            "final-only contribution at index {index} was not exact: actual={observed_final_only:.16e}, expected={expected_final_only:.16e}"
        );
        assert_eq!(
            parallel_point
                .contribution(&final_only_probe)
                .expect("parallel cataloged final-only contribution resolves")
                .to_bits(),
            observed_final_only.to_bits(),
            "final-only contribution differs between serial and chunk-parallel index {index}"
        );
        assert!(
            (serial_point.output_noise_density - expected).abs() <= 1.0e-10 * expected,
            "ordinary noise final_step count at index {index} was not exact: actual={:.16e}, expected={expected:.16e}",
            serial_point.output_noise_density
        );
    }

    let port_deck = Netlist::parse(&format!(
        "* SP port-noise final-step lifecycle\n\
         VPORT port 0 0\n\
         XLINK port out qres r=1k\n\
         X1 out 0 va_noise_final_step\n\
         .va \"{quiet}\" qres\n\
         .va \"{model}\" va_noise_final_step\n\
         .end\n"
    ))
    .expect("port final-step deck parses");
    let port_run = |workers| {
        let mut config = SimulationConfig::default();
        config.resource_limits.max_parallel_workers = workers;
        Engine::new(config)
            .run_port_noise_correlation_with_abort(
                &port_deck,
                &["VPORT".to_owned()],
                &frequencies,
                T_NOM,
                &rspice_core::NoAbort,
            )
            .expect("port final-step noise runs")
    };
    let port_serial = port_run(1);
    let port_parallel_config = port_run(4);
    for (index, (serial_point, parallel_point)) in
        port_serial.iter().zip(&port_parallel_config).enumerate()
    {
        let serial_density = serial_point.current_correlation[0][0];
        let parallel_density = parallel_point.current_correlation[0][0];
        assert_eq!(serial_density.re.to_bits(), parallel_density.re.to_bits());
        assert_eq!(serial_density.im.to_bits(), parallel_density.im.to_bits());
        let count = if index + 1 == frequencies.len() {
            2.0
        } else {
            1.0
        };
        let final_only_psd = if index + 1 == frequencies.len() {
            8.0e-18
        } else {
            0.0
        };
        let real_y = (1.0 + count) * 1.0e-3;
        let imag_y = 2.0 * std::f64::consts::PI * frequencies[index] * count * 1.0e-9;
        let expected =
            (count * 4.0e-18 + final_only_psd) * 1.0e-6 / (real_y * real_y + imag_y * imag_y);
        assert!(
            (serial_density.re - expected).abs() <= 1.0e-10 * expected
                && serial_density.im.abs() <= 1.0e-30,
            "port noise final_step count at index {index} was not exact: actual={serial_density:?}, expected={expected:.16e}"
        );
    }

    let _ = std::fs::remove_file(model);
    let _ = std::fs::remove_file(quiet);
}

use super::log_capture;

const SIGNED_NOISE: &str = r#"
`include "disciplines.vams"
module signed_noise(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ V(p, n) / 1000.0 + white_noise(1e-21, "thermal");
        I(p, n) <+ white_noise(-1e-20, "reversed_power");
    end
endmodule
"#;

/// A negative noise power contributes no noise, and the run warns once for
/// it, naming the instance, the source and the value, however many
/// frequencies evaluate it.
#[test]
fn a_negative_noise_power_contributes_nothing_and_warns_once() {
    let model = write_model("signed_noise.va", SIGNED_NOISE);
    let frequencies = [1.0, 1.0e3, 1.0e6];
    let (density, warnings) = log_capture::lines_logged(log::LevelFilter::Warn, || {
        output_noise(
            &format!(
                "* negative noise power\n\
                 i1 0 out dc 0\n\
                 XSIGNED out 0 signed_noise\n\
                 .va \"{model}\" signed_noise\n\
                 .end\n"
            ),
            "out",
            &frequencies,
        )
    });

    // Only the 1e-21 A^2/Hz source reaches the output, through 1 kOhm.
    for (frequency, density) in frequencies.iter().zip(&density) {
        assert!(
            (density / 1e-15 - 1.0).abs() < 1e-12,
            "{frequency} Hz: {density:e} V^2/Hz"
        );
    }
    let warnings: Vec<String> = warnings
        .into_iter()
        .filter(|warning| warning.contains("'reversed_power'"))
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].to_ascii_lowercase().contains("'xsigned'") && warnings[0].contains("-1e-20"),
        "{}",
        warnings[0]
    );
}

const LABELLED_NOISE: &str = r#"
`include "disciplines.vams"
`include "constants.vams"
module labelled_noise(p, n);
    inout p, n;
    electrical p, n;
    real id, gd;
    analog begin
        id = V(p, n) / 1000.0;
        gd = ddx(id, V(p));
        I(p, n) <+ id;
        I(p, n) <+ white_noise(2.0 * `P_Q * abs(id), "shot");
        I(p, n) <+ flicker_noise(1e-12 * abs(id), 1.0, "flicker");
        I(p, n) <+ white_noise(4.0 * `P_K * $temperature * gd, "Conductance");
        I(p, n) <+ white_noise(1e-24);
    end
endmodule
"#;

/// The ranked table names a module's noise sources by the labels the module
/// wrote, as written, for white, flicker and ddx-derived powers alike, and
/// names an unlabeled source after its position. Every one of them is the
/// device's own, even "shot" and "flicker", which read like their types; a
/// resistor declares none and is named after its type.
#[test]
fn ranked_contributions_name_sources_by_their_module_labels() {
    let model = write_model("labelled_noise.va", LABELLED_NOISE);
    let netlist = Netlist::parse(&format!(
        "* labelled noise\n\
         v1 in 0 dc 1 ac 1\n\
         r1 in out 1k\n\
         XL out 0 labelled_noise\n\
         .va \"{model}\" labelled_noise\n\
         .end\n"
    ))
    .expect("deck parses");
    let results = Engine::new(SimulationConfig::default())
        .run_noise_named_with_input_source_and_abort(
            &netlist,
            "out",
            None,
            "v1",
            &[1.0, 1e3, 1e6],
            T_NOM,
            &NoAbort,
        )
        .expect("noise analysis");
    let summary = rspice_core::analysis::IntegratedNoise::new(results).contribution_summary();

    let mut module = summary
        .iter()
        .filter(|row| row.device_name.eq_ignore_ascii_case("xl"))
        .map(|row| (row.mechanism.as_str(), row.mechanism_declared))
        .collect::<Vec<_>>();
    module.sort_unstable();
    assert_eq!(
        module,
        [
            ("Conductance", true),
            ("flicker", true),
            ("noise3", true),
            ("shot", true)
        ],
        "{summary:?}"
    );
    let resistor = summary
        .iter()
        .find(|row| row.device_name.eq_ignore_ascii_case("r1"))
        .expect("the resistor has a row");
    assert_eq!(
        (resistor.mechanism.as_str(), resistor.mechanism_declared),
        ("thermal", false)
    );
}

#[test]
fn va_white_noise_matches_native_resistor_thermal() {
    let model = write_model("nres.va", NOISY_RES);
    let frequencies = [1.0, 1.0e3, 1.0e6];

    // Native resistor: onoise(out) = 4kTR exactly
    let native = output_noise(
        "* native thermal\n\
         i1 0 out dc 0\n\
         r1 out 0 1k\n\
         .end\n",
        "out",
        &frequencies,
    );

    let va = output_noise(
        &format!(
            "* va thermal\n\
             i1 0 out dc 0\n\
             X1 out 0 nres r=1k\n\
             .va \"{model}\" nres\n\
             .end\n"
        ),
        "out",
        &frequencies,
    );

    let analytic = 4.0 * K_BOLTZMANN * T_NOM * 1.0e3;
    for (i, &freq) in frequencies.iter().enumerate() {
        assert!(
            ((native[i] - analytic) / analytic).abs() < 1e-9,
            "native thermal at {freq} Hz: {:.6e} vs 4kTR {analytic:.6e}",
            native[i]
        );
        assert!(
            ((va[i] - native[i]) / native[i]).abs() < 1e-9,
            "VA white_noise at {freq} Hz: {:.6e} vs native {:.6e}",
            va[i],
            native[i]
        );
    }
}

#[test]
fn rc_and_square_law_stage_match_ac_charge_and_integrated_noise() {
    use rspice_core::analysis::IntegratedNoise;
    use std::f64::consts::TAU;

    // Both stages see a 1 kΩ load. The common-source stage operates in
    // saturation at Vov = 1 V, Id = 1 mA and Vd = 1.5 V.
    // Its incremental capacitance is dQ/dV at that bias, not Q/V.
    let gm = 2e-3;
    let thermal = 4.0 * K_BOLTZMANN * T_NOM * 1e-3;
    let channel = 4.0 * K_BOLTZMANN * T_NOM * (2.0 / 3.0) * gm;
    for (name, body, gain, capacitance, channel_psd) in [
        (
            "rc_stage",
            r#"I(d,g)<+V(d,g)/1000.0+white_noise(4.0*1.380649e-23*$temperature/1000.0,"load");
               I(d,s)<+ddt(1e-6*V(d,s));"#,
            1.0,
            1e-6,
            0.0,
        ),
        (
            "square_law_stage",
            r#"I(d,b)<+V(d,b)/1000.0+white_noise(4.0*1.380649e-23*$temperature/1000.0,"load");
               I(d,s)<+0.001*(V(g,s)-0.5)*(V(g,s)-0.5);
               I(d,s)<+white_noise(4.0*1.380649e-23*$temperature*(2.0/3.0)*0.002*(V(g,s)-0.5),"channel");
               I(d,s)<+ddt(1e-6*V(d,s)+1e-7*V(d,s)*V(d,s));"#,
            -gm * 1e3,
            1e-6 + 2e-7 * 1.5,
            channel,
        ),
    ] {
        let path = write_model(
            &format!("{name}.va"),
            &format!(
                "module {name}(d,g,s,b); inout d,g,s,b; electrical d,g,s,b; analog begin {body} end endmodule"
            ),
        );
        let netlist = Netlist::parse(&format!(
            "* {name}\nVG gate 0 DC 1.5 AC 1\nVB bias 0 DC 2.5\nX1 out gate 0 bias {name}\n.va \"{path}\" {name}\n.end\n"
        )).unwrap();
        let engine = Engine::new(SimulationConfig::default());
        let corner = 1.0 / (TAU * 1e3 * capacitance);
        let frequencies: Vec<_> = (-160..=160)
            .map(|i| corner * 10f64.powf(f64::from(i) / 80.0))
            .collect();
        let ac = engine.run_ac(&netlist, &frequencies).unwrap();
        let out = ac[0]
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("out"))
            .unwrap();
        let noise = engine
            .run_noise_named_with_input_source_and_abort(
                &netlist,
                "out",
                None,
                "VG",
                &frequencies,
                T_NOM,
                &NoAbort,
            )
            .unwrap();
        assert_eq!(ac.len(), frequencies.len());
        assert_eq!(noise.len(), frequencies.len());
        let load = NoiseContributionProbe::parse("DNO(X1,load)").unwrap();
        let transistor = NoiseContributionProbe::parse("DNO(X1,channel)").unwrap();
        let close = |value: f64, expected: f64, tolerance: f64| {
            assert!(
                (value / expected - 1.0).abs() < tolerance,
                "{name}: {value:e}, expected {expected:e}"
            );
        };
        let dc_output_psd = (thermal + channel_psd) * 1e6;
        let input_psd = dc_output_psd / (gain * gain);
        for ((point, spectrum), &frequency) in ac.iter().zip(&noise).zip(&frequencies) {
            let x = frequency / corner;
            let power_ratio = 1.0 / (1.0 + x * x);
            let response = point.voltages[out];
            close(response.re, gain * power_ratio, 1e-8);
            close(response.im, -gain * x * power_ratio, 1e-8);
            close(spectrum.input_gain_squared, gain * gain * power_ratio, 1e-8);
            close(
                spectrum.output_noise_density,
                dc_output_psd * power_ratio,
                1e-8,
            );
            close(spectrum.input_referred_density, input_psd, 1e-8);
            close(
                spectrum.contribution(&load).unwrap(),
                thermal * 1e6 * power_ratio,
                1e-8,
            );
            if channel_psd > 0.0 {
                close(
                    spectrum.contribution(&transistor).unwrap(),
                    channel_psd * 1e6 * power_ratio,
                    1e-8,
                );
            }
        }
        // Power-law interpolation on 80 samples per decade approximates
        // the Lorentzian integral. Referred to the input the PSD is flat.
        let integral = IntegratedNoise::new(noise);
        let band = corner * (100f64.atan() - 0.01f64.atan());
        close(
            integral.total_output_noise().powi(2),
            dc_output_psd * band,
            1e-4,
        );
        close(
            integral.total_input_referred_noise().powi(2),
            input_psd * corner * 99.99,
            1e-8,
        );
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn a_floating_thermal_source_drives_equal_and_opposite_port_currents() {
    let path = write_model("two_port_noise.va", NOISY_RES);
    let netlist = Netlist::parse(&format!(
        "* floating resistor\nVP p 0 DC 0 AC 1\nVN n 0 DC 0\nX1 p n nres\n.va \"{path}\" nres\n.end\n"
    )).unwrap();
    let points = Engine::new(SimulationConfig::default())
        .run_port_noise_correlation_with_abort(
            &netlist,
            &["VP".into(), "VN".into()],
            &[1.0, 1e3, 1e6],
            T_NOM,
            &NoAbort,
        )
        .unwrap();
    let psd = 4.0 * K_BOLTZMANN * T_NOM / 1000.0;
    assert_eq!(points.len(), 3);
    for point in points {
        for i in 0..2 {
            for j in 0..2 {
                let expected = if i == j { psd } else { -psd };
                let actual = point.current_correlation[i][j];
                assert!(
                    (actual.re - expected).abs() < 1e-10 * psd && actual.im.abs() < 1e-10 * psd,
                    "{i},{j}: {actual:?}, expected {expected:e}"
                );
            }
        }
    }
    let _ = std::fs::remove_file(path);
}

/// A noise power may read its own branch's flow, a flow through an internal
/// node, or a value an `@(initial_step)` fixed. Each is read at the operating
/// point the analysis linearizes around, so a shot noise is 2qI at the solved
/// current and the event-fixed power is the value the event wrote.
#[test]
fn noise_powers_read_branch_flows_and_initial_step_values_at_the_operating_point() {
    const Q: f64 = 1.602176462e-19;
    let model = write_model(
        "flow_and_event_noise.va",
        r#"
`include "disciplines.vams"
module shot_noise(a, c);
    inout a, c;
    electrical a, c;
    parameter real r = 2k from (0:inf);
    real scale;
    analog begin
        @(initial_step) scale = 3.0;
        I(a, c) <+ V(a, c) / r;
        I(a, c) <+ white_noise(2*1.602176462e-19*abs(I(a, c)), "shot");
        I(a, c) <+ flicker_noise(scale*1e-20, 1.0, "fixed");
    end
endmodule

module inner_noise(a, c);
    inout a, c;
    electrical a, c, m;
    parameter real r = 2k from (0:inf);
    analog begin
        I(a, m) <+ V(a, m) / (r/2);
        I(m, c) <+ V(m, c) / (r/2);
        I(a, m) <+ white_noise(2*1.602176462e-19*abs(I(a, m)), "inner");
    end
endmodule
"#,
    );
    let frequencies = [1.0, 10.0, 1.0e3, 1.0e6];
    let deck = |module: &str| {
        format!(
            "* noise powers read flows and an initial-step value\n\
             I1 0 a dc 1m\n\
             X1 a 0 {module} r=2k\n\
             .va \"{model}\" {module}\n\
             .end\n"
        )
    };
    // 1 mA through 2 kOhm: across the whole resistor for the first module,
    // and, for the second, across the first 1 kOhm half the inner source
    // shunts.
    const CURRENT: f64 = 1.0e-3;
    let check = |module: &str, expected: fn(f64) -> f64| {
        let observed = output_noise(&deck(module), "a", &frequencies);
        for (frequency, density) in frequencies.into_iter().zip(observed) {
            let expected = expected(frequency);
            assert!(
                ((density - expected) / expected).abs() < 1.0e-12,
                "{module} at {frequency} Hz: {density:.16e}, expected {expected:.16e}"
            );
        }
    };
    check("shot_noise", |frequency| {
        (2.0 * Q * CURRENT + 3.0e-20 / frequency) * 2.0e3 * 2.0e3
    });
    check("inner_noise", |_| 2.0 * Q * CURRENT * 1.0e3 * 1.0e3);
}

/// The output noise at 1 kHz, over `1e-12` V²/Hz, of a 1 kOhm conductance
/// whose white noise current has the intensity `1e-18·g` A²/Hz: `g` itself.
/// `statements` set `g`, and `power` reads it. `V(c)` is 0.75 V.
fn measured_power(name: &str, statements: &str, power: &str) -> Result<f64, String> {
    let model = write_model(
        &format!("{name}.va"),
        &format!(
            "`include \"disciplines.vams\"\n\
             module {name}(p, n, c);\n\
             inout p, n, c; electrical p, n, c; real g;\n\
             analog begin\n\
             {statements}\n\
             I(p, n) <+ V(p, n) / 1.0e3 + white_noise(1.0e-18 * {power}, \"w\");\n\
             end\n\
             endmodule\n"
        ),
    );
    let netlist = Netlist::parse(&format!(
        "* noise that reads an operator with history\n\
         Vc c 0 0.75\n\
         I1 0 out 0\n\
         X1 out 0 c {name}\n\
         .va \"{model}\" {name}\n\
         .end\n"
    ))
    .expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let dc = engine.run_dc_op(&netlist).expect("dc op");
    let out = dc
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case("out"))
        .expect("the output node");
    let result = engine.run_noise_ports_with_abort(&netlist, out, None, &[1.0e3], T_NOM, &NoAbort);
    let _ = std::fs::remove_file(model);
    result
        .map(|points| points[0].output_noise_density / 1.0e-12)
        .map_err(|error| error.to_string())
}

fn assert_powers(cases: &[(&str, &str, &str, f64)]) {
    for &(name, statements, power, expected) in cases {
        let measured = measured_power(name, statements, power)
            .unwrap_or_else(|error| panic!("{name}: the noise is measured: {error}"));
        assert!(
            (measured - expected).abs() <= 1.0e-12 * expected.abs(),
            "{name}: {measured:.16e}, expected {expected:.16e}"
        );
    }
}

/// An operator with history has settled at an operating point, and a noise
/// power reads the value it settles to: a `transition`, a `slew` and an
/// `absdelay` pass their input on, a `laplace_*` and a `zi_*` filter multiply
/// it by their gain at zero frequency, and `last_crossing` has seen no
/// crossing, which is -1.
#[test]
fn a_noise_power_reads_the_settled_value_of_an_operator_with_history() {
    assert_powers(&[
        (
            "held_transition",
            "g = transition(V(c), 0.0, 1n, 1n);",
            "g",
            0.75,
        ),
        ("held_inline", "", "transition(V(c), 0.0, 1n, 1n)", 0.75),
        ("held_slew", "g = slew(V(c), 1.0e9, -1.0e9);", "g", 0.75),
        ("held_slew_one_rate", "g = slew(V(c), 1.0e9);", "g", 0.75),
        ("held_absdelay", "g = absdelay(V(c), 1n);", "g", 0.75),
        (
            "held_absdelay_max",
            "g = absdelay(V(c), 1n, 2n);",
            "g",
            0.75,
        ),
        (
            "held_laplace_nd",
            "g = laplace_nd(V(c), '{2.0, 1.0e-9}, '{4.0, 1.0e-9});",
            "g",
            0.375,
        ),
        (
            "held_laplace_np",
            "g = laplace_np(V(c), '{3.0}, '{-1.0e9, 0.0});",
            "g",
            2.25,
        ),
        // H(1) = (1 + 0.5)/(1 - 0.25) = 2
        (
            "held_zi_nd",
            "g = zi_nd(V(c), '{1.0, 0.5}, '{1.0, -0.25}, 1n);",
            "g",
            1.5,
        ),
        // H(1) = 1/(1 - 0.5) = 2
        (
            "held_zi_np",
            "g = zi_np(V(c), '{1.0}, '{0.5, 0.0}, 1n);",
            "g",
            1.5,
        ),
        (
            "held_crossing",
            "g = 3.0 + last_crossing(V(c) - 2.0, 1);",
            "g",
            2.0,
        ),
        // One filter inside another, beside a third.
        (
            "held_nested",
            "g = transition(slew(V(c), 1.0e9), 0.0, 1n) * absdelay(V(c), 1n);",
            "g",
            0.5625,
        ),
    ]);
}

/// A noise power that reads a variable an event controls reads the value the
/// operating point left it. A `cross` fires at none, an `above` that is met
/// fires once, and measuring the noise fires neither again.
#[test]
fn a_noise_power_reads_an_event_controlled_variable_at_its_accepted_value() {
    assert_powers(&[
        (
            "event_cross",
            "@(initial_step) g = 1.0; @(cross(V(c) - 0.5, 1)) g = 2.0;",
            "g",
            1.0,
        ),
        (
            "event_above",
            "@(initial_step) g = 1.0; @(above(V(c) - 0.5)) g = g + 2.0;",
            "g",
            3.0,
        ),
        (
            "event_above_not_met",
            "@(initial_step) g = 1.0; @(above(V(c) - 1.5)) g = g + 2.0;",
            "g",
            1.0,
        ),
        (
            "event_timer",
            "@(initial_step) g = 1.0; @(timer(1u, 1u)) g = 5.0;",
            "g",
            1.0,
        ),
    ]);
}

/// A filter of each kind on the square of V(c), and its name in a refusal.
/// Each has settled to its input.
const FILTERED_SQUARES: [(&str, &str, &str); 5] = [
    (
        "slope_transition",
        "transition(V(c)*V(c), 0.0, 1n, 1n)",
        "transition",
    ),
    ("slope_slew", "slew(V(c)*V(c), 1.0e9)", "slew"),
    ("slope_absdelay", "absdelay(V(c)*V(c), 1n)", "absdelay"),
    (
        "slope_laplace",
        "laplace_nd(V(c)*V(c), '{1.0}, '{1.0, 1.0e-9})",
        "laplace_*",
    ),
    ("slope_zi", "zi_nd(V(c)*V(c), '{1.0}, '{1.0}, 1n)", "zi_*"),
];

/// Native code has no form for the derivative of a filter's output in a noise
/// power. The refusal names the filter, and nothing stands in for the
/// derivative.
#[cfg(feature = "veriloga-native")]
#[test]
fn a_noise_power_that_cannot_be_compiled_names_the_operator_it_reads() {
    for (name, operator, shown) in FILTERED_SQUARES {
        let error = measured_power(name, &format!("g = ddx({operator}, V(c));"), "g")
            .expect_err("the derivative has no compiled form");
        assert!(
            error.contains(&format!(
                "Noise analysis cannot use module '{name}': RSpice could not compile its noise \
                 sources, which read `{shown}`."
            )),
            "{name}: {error}"
        );
    }
}

/// A build without native code evaluates the derivative of a filter's settled
/// output. V(c) is 0.75, and the derivative of its square is 2 V(c).
#[cfg(not(feature = "veriloga-native"))]
#[test]
fn a_noise_power_reads_the_derivative_of_a_filters_settled_output() {
    for (name, operator, _) in FILTERED_SQUARES {
        let statements = format!("g = ddx({operator}, V(c));");
        assert_powers(&[(name, &statements, "g", 2.0 * 0.75)]);
    }
}

const FLICKER_SOURCE: &str = r#"
`include "disciplines.vams"
module flsrc(p, n);
    inout p, n;
    electrical p, n;
    parameter real s1hz = 1.0e-18;
    parameter real ex = 1.0;
    analog I(p, n) <+ flicker_noise(s1hz, ex, "fl");
endmodule
"#;

#[test]
fn va_flicker_noise_follows_one_over_f() {
    let fl = write_model("flsrc.va", FLICKER_SOURCE);
    let quiet = write_model("qres.va", QUIET_RES);
    let frequencies = [1.0, 10.0, 100.0];

    // S/f into a noiseless 1k load: V² = S·R²/f
    let onoise = output_noise(
        &format!(
            "* flicker into quiet load\n\
             i1 0 out dc 0\n\
             X1 out 0 flsrc\n\
             X2 out 0 qres r=1k\n\
             .va \"{fl}\" flsrc\n\
             .va \"{quiet}\" qres\n\
             .end\n"
        ),
        "out",
        &frequencies,
    );
    for (i, &freq) in frequencies.iter().enumerate() {
        let analytic = 1.0e-18 * 1.0e6 / freq;
        assert!(
            ((onoise[i] - analytic) / analytic).abs() < 1e-9,
            "flicker at {freq} Hz: {:.6e} vs {analytic:.6e}",
            onoise[i]
        );
    }

    // Exponent 2 doubles the slope
    let onoise2 = output_noise(
        &format!(
            "* flicker exp 2\n\
             i1 0 out dc 0\n\
             X1 out 0 flsrc ex=2\n\
             X2 out 0 qres r=1k\n\
             .va \"{fl}\" flsrc\n\
             .va \"{quiet}\" qres\n\
             .end\n"
        ),
        "out",
        &frequencies,
    );
    for (i, &freq) in frequencies.iter().enumerate() {
        let analytic = 1.0e-18 * 1.0e6 / freq.powi(2);
        assert!(
            ((onoise2[i] - analytic) / analytic).abs() < 1e-9,
            "flicker^2 at {freq} Hz: {:.6e} vs {analytic:.6e}",
            onoise2[i]
        );
    }
}

const SCALED_GATED: &str = r#"
`include "disciplines.vams"
module sgn(p, n);
    inout p, n;
    electrical p, n;
    parameter real s = 1.0e-18;
    parameter real gain = 1.0;
    parameter integer en = 1;
    analog begin
        if (en)
            I(p, n) <+ gain * white_noise(s, "scaled");
    end
endmodule
"#;

#[test]
fn amplitude_squares_into_psd_and_guards_gate_it() {
    let sgn = write_model("sgn.va", SCALED_GATED);
    let quiet = write_model("qres2.va", QUIET_RES);
    let frequencies = [1.0e3];

    let deck = |params: &str| {
        format!(
            "* scaled noise\n\
             i1 0 out dc 0\n\
             X1 out 0 sgn {params}\n\
             X2 out 0 qres r=1k\n\
             .va \"{sgn}\" sgn\n\
             .va \"{quiet}\" qres\n\
             .end\n"
        )
    };

    // gain scales the PSD by gain²: 3² · 1e-18 · (1k)² = 9e-12
    let scaled = output_noise(&deck("gain=3"), "out", &frequencies);
    let analytic = 9.0 * 1.0e-18 * 1.0e6;
    assert!(
        ((scaled[0] - analytic) / analytic).abs() < 1e-9,
        "gain²·S·R²: {:.6e} vs {analytic:.6e}",
        scaled[0]
    );

    // Disabled guard removes the source entirely
    let gated = output_noise(&deck("en=0"), "out", &frequencies);
    assert!(
        gated[0].abs() < 1e-30,
        "disabled source must contribute nothing, got {:.3e}",
        gated[0]
    );
}

const TABLE_SOURCE: &str = r#"
`include "disciplines.vams"
module tblsrc(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ noise_table('{1.0, 1.0e-18, 100.0, 3.0e-18}, "tbl");
endmodule
"#;

const TABLE_LOG_SOURCE: &str = r#"
`include "disciplines.vams"
module tbllog(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ noise_table_log('{1.0, 1.0e-18, 100.0, 1.0e-16}, "tbl");
endmodule
"#;

#[test]
fn measured_spectra_match_inline_density_and_integrated_power() {
    use rspice_core::analysis::IntegratedNoise;
    for (operator, second, exponent) in
        [("noise_table", "1e-12", 1), ("noise_table_log", "1e-11", 2)]
    {
        let name = format!("measured_{operator}.dat");
        write_model(&name, &format!("10 {second}\n1 1e-13\n"));
        let simulate = |operand: &str, suffix: &str| {
            let source = format!(
                "module measured(p,n); inout p,n; electrical p,n;
                analog I(p,n)<+V(p,n)/1000.0+{operator}({operand},\"measured\"); endmodule"
            );
            let path = write_model(&format!("measured_{operator}_{suffix}.va"), &source);
            let deck=Netlist::parse(&format!("measured noise\nIa 0 out dc 0 ac 1\nX1 out 0 measured\n.va \"{path}\" measured\n.end\n")).unwrap();
            Engine::new(Default::default())
                .run_noise_named_with_input_source_and_abort(
                    &deck,
                    "out",
                    None,
                    "Ia",
                    &[0.25, 1.0, 5.5, 10.0, 20.0],
                    T_NOM,
                    &NoAbort,
                )
                .unwrap()
        };
        let measured = simulate(&format!("\"{name}\""), "file");
        let inline = simulate(&format!("'{{1,1e-13,10,{second}}}"), "inline");
        let close = |actual: f64, expected: f64| {
            assert!(
                (actual / expected - 1.0).abs() < 1e-9,
                "{operator} {actual:e} expected {expected:e}"
            )
        };
        for (point, reference) in measured.iter().zip(&inline) {
            let psd = point.frequency.clamp(1.0, 10.0).powi(exponent) * 1e-13;
            close(point.input_referred_density, psd);
            close(point.output_noise_density, psd * 1e6);
            close(point.output_noise_density, reference.output_noise_density);
        }
        if exponent == 1 {
            close(measured[2].input_referred_density, 5.5e-13);
        }
        // Power-law segment, plus both constant tails. The 1 kOhm load is noiseless.
        let power = 1e-7
            * (0.75
                + (10.0_f64.powi(exponent + 1) - 1.0) / f64::from(exponent + 1)
                + 10.0 * 10.0_f64.powi(exponent));
        for points in [measured, inline] {
            close(
                IntegratedNoise::new(points).total_output_noise().powi(2),
                power,
            );
        }
    }
}

#[test]
fn measured_sources_are_independent_unless_one_process_is_reused() {
    write_model("correlated.dat", "1 1e-13\n10 1e-12");
    let expression = "noise_table(\"correlated.dat\",\"shared\")";
    for (suffix, second, expected) in [("new", expression, 1.1e-6), ("reuse", "sample", 0.0)] {
        let path=write_model(&format!("correlated_{suffix}.va"),&format!(
            "module sensor(p,n); inout p,n; electrical p,n; real sample;
             analog begin sample={expression}; I(p,n)<+V(p,n)/1000.0 + sample - {second}; end endmodule"));
        let noise = output_noise(
            &format!("noise\nIa 0 out dc 0\nX1 out 0 sensor\n.va \"{path}\" sensor\n.end\n"),
            "out",
            &[5.5],
        );
        assert!((noise[0] - expected).abs() < 1e-15, "{suffix} {}", noise[0]);
    }
}

#[test]
fn measured_files_are_instance_parameters_and_cache_dependencies() {
    let path = write_model(
        "file_parameter.va",
        r#"module sensor(p,n); inout p,n; electrical p,n;
        (* type="instance" *) parameter string data="sensor_a.dat";
        analog I(p,n)<+V(p,n)/1000.0 + noise_table(data,"measured"); endmodule"#,
    );
    write_model("sensor_a.dat", "1 1e-13\n10 1e-12");
    // A registration compiled with just the default file cannot supply
    // another instance's spectrum or track that spectrum's dependencies.
    let registered = rspice_veriloga::VerilogACompiler::default()
        .compile_file_runtime_with_metadata_and_control(
            std::path::Path::new(&path),
            None,
            &rspice_veriloga::NoPipelineControl,
        )
        .unwrap();
    rspice_core::register_precompiled_veriloga_runtime_with_dependencies(
        &path,
        &registered.dependencies,
        registered.model,
        registered.canonical_ir,
    )
    .unwrap();
    let b = write_model("sensor_b.dat", "1 2e-13\n10 2e-12");
    let deck = format!(
        "noise\nIa 0 a dc 0\nIb 0 b dc 0\nX1 a 0 sensor\nX2 b 0 sensor data=\"sensor_b.dat\"\n.va \"{path}\" sensor\n.end\n"
    );
    let paths = Engine::new(Default::default())
        .veriloga_source_dependencies_with_abort(&Netlist::parse(&deck).unwrap(), &NoAbort)
        .unwrap();
    assert!(paths.iter().any(|path| path.ends_with("sensor_b.dat")));
    let check = |node: &str, expected: f64| {
        let actual = output_noise(&deck, node, &[5.5])[0];
        assert!(
            (actual / expected - 1.0).abs() < 1e-9,
            "{node} {actual:e} expected {expected:e}"
        );
    };
    check("a", 5.5e-7);
    check("b", 1.1e-6);
    std::fs::write(b, "1 3e-13\n10 3e-12").unwrap();
    check("b", 1.65e-6);
    check("a", 5.5e-7);
    let card = deck.replace(
        "X2 b 0 sensor",
        ".model sensor_card sensor data=\"sensor_a.dat\"\nX2 b 0 sensor_card",
    );
    let actual = output_noise(&card, "b", &[5.5])[0];
    assert!(
        (actual / 1.65e-6 - 1.0).abs() < 1e-9,
        "card override: {actual:e}"
    );
}

#[test]
fn noise_table_interpolates_and_clamps() {
    let tbl = write_model("tblsrc.va", TABLE_SOURCE);
    let quiet = write_model("qres3.va", QUIET_RES);
    // Endpoints, the linear midpoint of [1, 100] at 50.5 Hz, and a
    // clamped point beyond the table
    let frequencies = [1.0, 50.5, 100.0, 1.0e4];
    let onoise = output_noise(
        &format!(
            "* table noise into quiet load\n\
             i1 0 out dc 0\n\
             X1 out 0 tblsrc\n\
             X2 out 0 qres r=1k\n\
             .va \"{tbl}\" tblsrc\n\
             .va \"{quiet}\" qres\n\
             .end\n"
        ),
        "out",
        &frequencies,
    );
    let r_sq = 1.0e6;
    let expected = [1.0e-18, 2.0e-18, 3.0e-18, 3.0e-18];
    for i in 0..frequencies.len() {
        let analytic = expected[i] * r_sq;
        assert!(
            ((onoise[i] - analytic) / analytic).abs() < 1e-9,
            "table at {} Hz: {:.6e} vs {analytic:.6e}",
            frequencies[i],
            onoise[i]
        );
    }
}

#[test]
fn noise_table_log_interpolates_in_log_coordinates() {
    let tbl = write_model("tbllog.va", TABLE_LOG_SOURCE);
    let quiet = write_model("qres4.va", QUIET_RES);
    // Two decades from 1e-18 to 1e-16: the log-log midpoint at 10 Hz is
    // exactly 1e-17
    let onoise = output_noise(
        &format!(
            "* log table noise\n\
             i1 0 out dc 0\n\
             X1 out 0 tbllog\n\
             X2 out 0 qres r=1k\n\
             .va \"{tbl}\" tbllog\n\
             .va \"{quiet}\" qres\n\
             .end\n"
        ),
        "out",
        &[10.0],
    );
    let analytic = 1.0e-17 * 1.0e6;
    assert!(
        ((onoise[0] - analytic) / analytic).abs() < 1e-9,
        "log-log midpoint: {:.6e} vs {analytic:.6e}",
        onoise[0]
    );
}

const SERIES_VNOISE: &str = r#"
`include "disciplines.vams"
module vn(p, n);
    inout p, n;
    electrical p, n;
    parameter real sv = 1.0e-12;
    analog V(p, n) <+ white_noise(sv, "emf");
endmodule
"#;

#[test]
fn series_voltage_noise_reaches_the_output() {
    let vn = write_model("vn.va", SERIES_VNOISE);
    let frequencies = [1.0e3, 1.0e5];

    // v1 (ideal, 0 V) - X1 series EMF - out loaded by 1k: the full EMF
    // appears at out, so onoise = sv
    let onoise = output_noise(
        &format!(
            "* series voltage noise\n\
             v1 a 0 dc 0\n\
             X1 a out vn\n\
             r1 out 0 1k\n\
             .va \"{vn}\" vn\n\
             .end\n"
        ),
        "out",
        &frequencies,
    );
    for (i, &freq) in frequencies.iter().enumerate() {
        // r1's own thermal noise is shorted by the ideal EMF loop:
        // the output impedance at `out` is 0, so only sv remains
        let analytic = 1.0e-12;
        assert!(
            ((onoise[i] - analytic) / analytic).abs() < 1e-9,
            "series EMF at {freq} Hz: {:.6e} vs {analytic:.6e}",
            onoise[i]
        );
    }
}

#[test]
fn va_noise_runtime_errors_are_simulation_errors_not_panics() {
    let model = write_model(
        "noise_runtime_oob.va",
        r#"
`include "disciplines.vams"

module va_noise_oob(p, n);
    inout p, n;
    electrical p, n;
    real w[1:4];
    integer i;
    analog begin
        i = analysis("noise") ? 5 : 1;
        w[i] = 1.0e-18;
        I(p, n) <+ V(p, n) * 1.0e-3 + white_noise(w[i], "bad");
    end
endmodule
"#,
    );

    let deck = format!(
        "* veriloga noise runtime diagnostic\n\
         V1 in 0 DC 1 AC 1\n\
         XBAD in 0 va_noise_oob\n\
         .va \"{model}\" va_noise_oob\n\
         .end\n"
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let engine = Engine::new(SimulationConfig::default());
    let dc = engine.run_dc_op(&netlist).expect("dc op");
    let input = dc
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("in"))
        .expect("input node");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.run_noise_ports_with_abort(&netlist, input, None, &[1.0e3], T_NOM, &NoAbort)
    }));

    let _ = std::fs::remove_file(model);

    let result = result.expect("Verilog-A noise runtime errors must not panic");
    let err = result.expect_err("noise runtime error must be reported to the caller");
    let text = err.to_string();
    assert!(
        text.contains("Verilog-A") && (text.contains("Array index 5") || text.contains("[1:4]")),
        "diagnostic should identify the Verilog-A noise array bounds error, got: {text}"
    );
}

#[test]
fn noise_transfer_matrices_expose_noise_identity_without_changing_ac() {
    let model = write_model(
        "noise_analysis_identity.va",
        r#"
`include "disciplines.vams"

module va_noise_analysis_identity(p, n);
    inout p, n;
    electrical p, n;
    parameter real g_dc = 1.0e-3;
    parameter real g_ac = 1.0e-3;
    parameter real g_noise = 1.0e-3;
    parameter real c_ac = 0.0;
    parameter real c_noise = 0.0;
    real g;
    real c;
    analog begin
        g = analysis("noise") ? g_noise : (analysis("ac") ? g_ac : g_dc);
        c = analysis("noise") ? c_noise : c_ac;
        I(p, n) <+ g * V(p, n);
        I(p, n) <+ ddt(c * V(p, n));
    end
endmodule
"#,
    );
    let source_model = write_model(
        "noise_analysis_identity_source.va",
        r#"
`include "disciplines.vams"

module va_noise_analysis_identity_source(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ white_noise(4.0e-18, "source");
endmodule
"#,
    );

    let deck = format!(
        "* veriloga physical small-signal analysis identity\n\
         VPORT port 0 DC 0 AC 1\n\
         XLINK port out va_noise_analysis_identity g_dc=1m g_ac=1m g_noise=1m c_ac=0 c_noise=0\n\
         XCOND out 0 va_noise_analysis_identity g_dc=1m g_ac=4m g_noise=1m c_ac=0 c_noise=1u\n\
         XNOISE out 0 va_noise_analysis_identity_source\n\
         .va \"{model}\" va_noise_analysis_identity\n\
         .va \"{source_model}\" va_noise_analysis_identity_source\n\
         .end\n"
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let engine = Engine::new(SimulationConfig::default());
    let frequencies = [10.0, 1.0e3];

    // AC must retain its own identity: the 1 mS link drives the 4 mS
    // analysis("ac") shunt, so V(out)/V(port) = 1 / (1 + 4) = 0.2.
    let ac = engine.run_ac(&netlist, &frequencies).expect("AC runs");
    let output = ac[0]
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("output node");
    for point in &ac {
        let gain = point.voltages[output];
        assert!(
            (gain.re - 0.2).abs() <= 1.0e-12 && gain.im.abs() <= 1.0e-12,
            "AC must expose analysis(\"ac\"), got V(out)={gain:?}"
        );
    }

    // Noise must instead use the 1 mS and 1 uF analysis("noise") shunt.
    // The 4e-18 A²/Hz source sees 2 mS + jw*1 uF in total.
    let ordinary = engine
        .run_noise_named_with_input_source_and_abort(
            &netlist,
            "out",
            None,
            "VPORT",
            &frequencies,
            T_NOM,
            &NoAbort,
        )
        .expect("ordinary noise runs");
    for point in &ordinary {
        let omega_c = 2.0 * std::f64::consts::PI * point.frequency * 1.0e-6;
        let denominator_norm_squared = (2.0e-3_f64).powi(2) + omega_c.powi(2);
        let expected = 4.0e-18 / denominator_norm_squared;
        assert!(
            (point.output_noise_density - expected).abs() <= 1.0e-9 * expected,
            "ordinary noise matrix must expose analysis(\"noise\"): actual={:.16e}, expected={expected:.16e}, contributions={:?}",
            point.output_noise_density,
            point.contributions
        );
    }

    // SP port noise uses the same physical noise identity. With VPORT
    // shorted, the Norton current is the source current scaled by the 1 mS
    // link over the same complex total admittance.
    let port = engine
        .run_port_noise_correlation_with_abort(
            &netlist,
            &["VPORT".to_owned()],
            &frequencies,
            T_NOM,
            &rspice_core::NoAbort,
        )
        .expect("SP port noise runs");
    for point in &port {
        let density = point.current_correlation[0][0];
        let omega_c = 2.0 * std::f64::consts::PI * point.frequency * 1.0e-6;
        let denominator_norm_squared = (2.0e-3_f64).powi(2) + omega_c.powi(2);
        let expected = 4.0e-18 * (1.0e-3_f64).powi(2) / denominator_norm_squared;
        assert!(
            (density.re - expected).abs() <= 1.0e-9 * expected && density.im.abs() <= 1.0e-30,
            "SP port-noise matrix must expose analysis(\"noise\"): actual={density:?}, expected={expected:.16e}"
        );
    }

    let _ = std::fs::remove_file(model);
    let _ = std::fs::remove_file(source_model);
}

#[test]
fn va_noise_linearization_errors_are_simulation_errors_not_panics() {
    let model = write_model(
        "noise_linearization_oob.va",
        r#"
`include "disciplines.vams"

module va_noise_linearization_oob(p, n);
    inout p, n;
    electrical p, n;
    real w[1:4];
    integer armed;
    integer i;
    analog begin
        i = (analysis("noise") && armed != 0) ? 5 : 1;
        @(initial_step("noise")) armed = 1;
        w[i] = 1.0e-3;
        I(p, n) <+ w[i] * V(p, n) + white_noise(1.0e-18, "wn");
    end
endmodule
"#,
    );

    let deck = format!(
        "* veriloga noise-linearization diagnostic\n\
         V1 in 0 DC 1 AC 1\n\
         XBAD in 0 va_noise_linearization_oob\n\
         .va \"{model}\" va_noise_linearization_oob\n\
         .end\n"
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let engine = Engine::new(SimulationConfig::default());
    let dc = engine.run_dc_op(&netlist).expect("dc op");
    let input = dc
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("in"))
        .expect("input node");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.run_noise_ports_with_abort(&netlist, input, None, &[1.0e3], T_NOM, &NoAbort)
    }));

    let _ = std::fs::remove_file(model);

    let result = result.expect("Verilog-A noise-linearization errors must not panic");
    let err = result.expect_err("noise-linearization runtime error must be reported to the caller");
    let text = err.to_string();
    assert!(
        text.contains("Verilog-A") && (text.contains("Array index 5") || text.contains("[1:4]")),
        "diagnostic should identify the Verilog-A noise-linearization array bounds error, got: {text}"
    );
}
