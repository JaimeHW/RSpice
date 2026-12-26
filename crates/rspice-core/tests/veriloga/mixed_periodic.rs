//! Driven mixed-state period maps through the public engine.
use rspice_core::analysis::PssConfig;
use rspice_core::{Engine, Netlist, SimulationError};
use std::sync::atomic::{AtomicU64, Ordering};

struct Divider {
    deck: Netlist,
    file: std::path::PathBuf,
}
impl Drop for Divider {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

fn divider(extra: &str) -> Divider {
    driver(
        &format!(
            "reg q, clk;
  initial begin clk = 0; q = 0; end
  always #5 clk = ~clk;
  always @(posedge clk) q <= ~q;
  {extra}
  analog I(y) <+ (V(y) - q) / 1000;"
        ),
        false,
    )
}

fn pulse() -> Divider {
    driver(
        "output q; reg q; wreal level;
  initial q = 1;
  always begin #3 q = 0; #7 q = 1; end
  assign level = q ? 1.0 : 0.0;
  analog I(y) <+ (V(y) - level) / 1000;",
        true,
    )
}

fn driver(body: &str, bridge: bool) -> Divider {
    let (port, connection, load) = if bridge {
        (",q", " q", "rq q 0 1k")
    } else {
        ("", "", "")
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let file = std::env::temp_dir().join(format!(
        "rspice-periodic-{}-{}.vams",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(
        &file,
        format!(
            r#"
`timescale 1ns/1ps
`include "disciplines.vams"
module divider(y{port});
  output y; electrical y;
  {body}
endmodule
"#
        ),
    )
    .unwrap();
    let deck = Netlist::parse(&format!(
        "* divider driving a 5 ns RC\nxdiv y{connection} divider\ncy y 0 5p\n{load}\n.va \"{}\" divider\n.end\n",
        file.to_string_lossy().replace('\\', "/")
    )).unwrap();
    Divider { deck, file }
}

fn config(frequency: f64) -> PssConfig {
    PssConfig::new(frequency)
        .with_harmonics(5)
        .with_tstab(80e-9)
}

#[test]
fn divider_closes_at_half_the_clock_and_matches_the_transient() {
    let divider = divider("");
    let engine = Engine::default();
    let orbit = engine
        .run_pss(&divider.deck, config(50e6))
        .expect("20 ns orbit")
        .result;
    assert!((orbit.period - 20e-9).abs() < 1e-20);
    let node = orbit
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("y"))
        .unwrap_or_else(|| panic!("orbit nodes {:?}", orbit.node_names));
    let values = &orbit.waveforms[node].values;
    let tran = engine.run_tran(&divider.deck, 240e-9, 20e-12).unwrap();
    let waveform = tran.try_voltage_waveform_named("y").unwrap();
    // q rises at 5 ns and falls at 15 ns. The settled endpoints
    // of its 50% duty cycle RC are d/(1+d) and 1/(1+d).
    let d = (-2.0_f64).exp();
    for i in 0..20 {
        let t = i as f64 * 1e-9;
        let measured = sample(&orbit.time, values, t);
        let reference = sample(&tran.time, waveform, 200e-9 + t);
        let elapsed = (t - 5e-9).rem_euclid(20e-9);
        let expected = if elapsed < 10e-9 {
            1.0 - (-elapsed / 5e-9).exp() / (1.0 + d)
        } else {
            (-(elapsed - 10e-9) / 5e-9).exp() / (1.0 + d)
        };
        assert!(
            (measured - expected).abs() < 1e-3 && (measured - reference).abs() < 1e-3,
            "at {i} ns, PSS {measured}, transient {reference}, exact {expected}"
        );
    }
}

fn sample(times: &[f64], values: &[f64], t: f64) -> f64 {
    let j = times
        .partition_point(|&point| point < t)
        .clamp(1, times.len() - 1);
    values[j - 1] + (values[j] - values[j - 1]) * ((t - times[j - 1]) / (times[j] - times[j - 1]))
}

#[test]
fn an_edge_on_the_period_boundary_closes_the_real_net_and_the_inserted_dac() {
    let wave = pulse();
    let engine = Engine::default();
    let orbit = engine
        .run_pss(&wave.deck, config(100e6))
        .expect("30% duty orbit")
        .result;
    let tran = engine.run_tran(&wave.deck, 220e-9, 20e-12).unwrap();
    for name in ["y", "q"] {
        let node = orbit
            .node_names
            .iter()
            .position(|actual| actual.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("orbit nodes {:?}", orbit.node_names));
        let values = &orbit.waveforms[node].values;
        let reference = tran.try_voltage_waveform_named(name).unwrap();
        for i in 0..20 {
            let t = i as f64 * 0.5e-9;
            if name == "q" && (i == 0 || i == 6) {
                continue;
            }
            let measured = sample(&orbit.time, values, t);
            let expected = sample(&tran.time, reference, 200e-9 + t);
            assert!(
                (measured - expected).abs() < 1e-3,
                "{name} at {t:e} s, PSS {measured}, transient {expected}"
            );
        }
    }
}

#[test]
fn clock_read_nested_inside_a_wait_cannot_certify_an_orbit() {
    let wave = divider("reg seen; initial seen = 0; always @(clk & ($time > 1000)) seen = ~seen;");
    let error = Engine::default()
        .run_pss(&wave.deck, config(50e6))
        .expect_err("the event can wake on a later orbit");
    assert_absolute_time(error);
}

#[test]
fn absolute_time_hidden_in_a_distributed_delay_blocks_periodic_replay() {
    let wave = driver(
        "reg q = 0; always #5 q = ~q;
         wire delayed; assign #(1 + ($time > 1000)) delayed = q;
         analog I(y) <+ (V(y) - q)/1000;",
        false,
    );
    let engine = Engine::default();
    assert_absolute_time(engine.run_pss(&wave.deck, config(100e6)).unwrap_err());
    assert_absolute_time(
        engine
            .run_hb(&wave.deck, rspice_core::analysis::HbConfig::new(100e6))
            .unwrap_err(),
    );
}

fn assert_absolute_time(error: SimulationError) {
    let SimulationError::UnsupportedCapability(refusal) = &error else {
        panic!("{error}")
    };
    assert_eq!(refusal.capability, "analysis.mixed_signal.discrete_state");
    assert!(error.to_string().contains("absolute time"), "{error}");
}

#[test]
fn a_requested_period_between_hdl_ticks_is_refused() {
    let wave = divider("");
    let error = Engine::default()
        .run_pss(&wave.deck, config(1.0 / 20.0005e-9))
        .expect_err("half tick offset");
    assert!(
        error
            .to_string()
            .contains("integer number of linked HDL ticks"),
        "{error}"
    );
}

fn expect_not_periodic(divider: Divider, frequency: f64) -> String {
    let error = Engine::default()
        .run_pss(&divider.deck, config(frequency))
        .expect_err("the discrete state cannot close");
    let SimulationError::UnsupportedCapability(refusal) = &error else {
        panic!("{error}")
    };
    assert_eq!(
        refusal.capability, "analysis.pss.discrete_state_not_periodic",
        "{error}"
    );
    error.to_string()
}

#[test]
fn divider_rejects_the_undivided_clock() {
    let error = expect_not_periodic(divider(""), 100e6);
    assert!(
        error.contains("xdiv.q") && error.contains("2 periods"),
        "{error}"
    );
}

#[test]
fn a_pending_one_shot_prevents_false_closure_even_before_it_runs() {
    let error = expect_not_periodic(divider("initial #100000 q = 0;"), 50e6);
    assert!(error.contains("scheduler"), "{error}");
}

/// A 30% rectangular drive has nonzero even harmonics. Its pulse begins at
/// phase zero, so this also detects a one-sample shift at the seam.
#[test]
fn harmonic_balance_integrates_the_actual_edges_before_the_rc() {
    use rspice_core::Complex64;
    use rspice_core::analysis::HbConfig;
    let wave = pulse();
    let engine = Engine::default();
    let hb = engine
        .run_hb(&wave.deck, HbConfig::new(100e6).with_harmonics(7))
        .expect("certified HDL forcing");
    assert!(hb.converged);
    let tran = engine.run_tran(&wave.deck, 220e-9, 20e-12).unwrap();
    for name in ["y", "q"] {
        let output = hb
            .result
            .spectral_voltages
            .iter()
            .find(|v| v.node_name.eq_ignore_ascii_case(name))
            .expect("driven net");
        let samples = tran.try_voltage_waveform_named(name).unwrap();
        let high = sample(&tran.time, samples, 201e-9);
        let low = sample(&tran.time, samples, 205e-9);
        let (low, swing, tau) = if name == "y" {
            (0.0, 1.0, 5e-9)
        } else {
            assert!(high - low > 0.5);
            (low, high - low, 0.0)
        };
        assert!(
            (output.dc() - low - swing * 0.3).abs() < 2e-6,
            "{name} dc {}",
            output.dc()
        );
        for harmonic in [1, 2, 3, 4, 7] {
            let k = std::f64::consts::PI * harmonic as f64;
            let expected = Complex64::from_polar(2.0 * swing * (0.3 * k).sin() / k, -0.3 * k)
                / Complex64::new(1.0, 2.0 * k * 100e6 * tau);
            let actual = output.coefficients[harmonic];
            let mut reference = Complex64::default();
            let count = 2000;
            for i in 0..count {
                let phase = (i as f64 + 0.5) / count as f64;
                let signal = sample(&tran.time, samples, 200e-9 + phase * 10e-9);
                reference += Complex64::from_polar(2.0 * signal / (count as f64), -2.0 * k * phase);
            }
            assert!(
                (actual - expected).norm() < 2e-6 && (actual - reference).norm() < 1e-3,
                "{name} H{harmonic}, exact {expected}, HB {actual}, transient {reference}"
            );
        }
    }
}

#[test]
fn harmonic_balance_preserves_signed_zero_edges_in_real_controls() {
    use rspice_core::Complex64;
    use rspice_core::analysis::HbConfig;
    let wave = driver(
        "real x; initial x=0.0;
         always begin #5 x=-0.0; #5 x=0.0; end
         analog I(y)<+(V(y)-atan2(x,-1.0))/1000.0;",
        false,
    );
    let hb = Engine::default()
        .run_hb(&wave.deck, HbConfig::new(100e6).with_harmonics(5))
        .unwrap();
    let y = hb
        .result
        .spectral_voltages
        .iter()
        .find(|v| v.node_name.eq_ignore_ascii_case("y"))
        .unwrap();
    // The +/- pi square wave has a 4 V sine fundamental before the 5 ns RC.
    let expected = Complex64::new(0., -4.) / Complex64::new(1., std::f64::consts::PI);
    assert!(y.dc().abs() < 2e-6, "dc {}", y.dc());
    assert!((y.coefficients[1] - expected).norm() < 2e-6);
}

/// A held charge creates impulses at both edges, including the period seam.
/// Check their phase and magnitude independently of the collocation grid.
#[test]
fn harmonic_balance_integrates_held_charge() {
    use rspice_core::Complex64;
    use rspice_core::analysis::HbConfig;
    let wave = driver(
        "reg q; initial q = 1;
         always begin #3 q = 0; #7 q = 1; end
         analog I(y) <+ V(y)/1000 - ddt(q * 2e-12);",
        false,
    );
    for factor in [2, 8] {
        let hb = Engine::default()
            .run_hb(
                &wave.deck,
                HbConfig::new(100e6)
                    .with_harmonics(7)
                    .with_oversample(factor),
            )
            .expect("charge drive");
        assert!(hb.converged);
        let output = hb
            .result
            .spectral_voltages
            .iter()
            .find(|v| v.node_name.eq_ignore_ascii_case("y"))
            .expect("RC output");
        assert!(output.dc().abs() < 2e-6, "dc {}", output.dc());
        for harmonic in 1..=7 {
            let k = std::f64::consts::PI * harmonic as f64;
            let pulse = Complex64::from_polar(2.0 * (0.3 * k).sin() / k, -0.3 * k);
            let jw = Complex64::new(0.0, 2.0 * k * 100e6);
            let expected = pulse * (jw * 2e-12) / (0.001 + jw * 5e-12);
            let actual = output.coefficients[harmonic];
            assert!(
                (actual - expected).norm() < 2e-6,
                "oversample {factor} H{harmonic}, exact {expected}, HB {actual}"
            );
        }
    }
}

#[test]
fn harmonic_balance_refuses_a_non_repeating_pending_process() {
    let wave = divider("initial #100000 q = 0;");
    let error = Engine::default()
        .run_hb(
            &wave.deck,
            rspice_core::analysis::HbConfig::new(50e6).with_harmonics(3),
        )
        .expect_err("scheduler does not repeat");
    let SimulationError::UnsupportedCapability(refusal) = &error else {
        panic!("{error}")
    };
    assert_eq!(
        refusal.capability, "analysis.mixed_signal.discrete_state",
        "{error}"
    );
    assert!(error.to_string().contains("scheduler"), "{error}");
}

#[test]
fn harmonic_balance_refuses_time_inside_an_event_expression() {
    let wave = divider("reg seen; initial seen = 0; always @(clk & ($time > 1000)) seen = ~seen;");
    let error = Engine::default()
        .run_hb(&wave.deck, rspice_core::analysis::HbConfig::new(50e6))
        .expect_err("digital forcing depends on time");
    assert_absolute_time(error);
}

#[test]
fn harmonic_balance_refuses_analog_feedback_into_the_drive() {
    let wave = driver(
        "reg q; initial q = 0; always #5 q = V(y) < 0.5;
        analog I(y) <+ (V(y) - q) / 1000;",
        false,
    );
    let error = Engine::default()
        .run_hb(&wave.deck, rspice_core::analysis::HbConfig::new(100e6))
        .expect_err("analog feedback needs coupled event shooting");
    assert!(
        error.to_string().contains("depends on the analog solution"),
        "{error}"
    );
}

#[test]
fn a_mixed_integrator_repeats_its_accepted_history() {
    let wave = driver(
        "reg q; initial q = 0; always #5 q = ~q;
        analog I(y) <+ (V(y) - idt((q - V(y))/5e-9,0)) / 1000;",
        false,
    );
    let engine = Engine::default();
    let orbit = engine
        .run_pss(&wave.deck, config(100e6))
        .expect("mixed integrator orbit")
        .result;
    let tran = engine.run_tran(&wave.deck, 220e-9, 20e-12).unwrap();
    let node = orbit
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("y"))
        .unwrap();
    let reference = tran.try_voltage_waveform_named("y").unwrap();
    for i in 0..20 {
        let t = i as f64 * 0.5e-9;
        let measured = sample(&orbit.time, &orbit.waveforms[node].values, t);
        let expected = sample(&tran.time, reference, 200e-9 + t);
        assert!(
            (measured - expected).abs() < 1e-3,
            "at {t:e} s, PSS {measured}, transient {expected}"
        );
    }
}

fn corpus(design: &str, analysis: &str) -> Netlist {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../tests/mixed-corpus/{design}/deck/mx.{analysis}.cir"
    ));
    Netlist::parse_file(&path).unwrap()
}

fn assert_mixed_refusal(error: SimulationError, instance: &str) {
    let SimulationError::UnsupportedCapability(refusal) = &error else {
        panic!("{error}")
    };
    assert_eq!(
        refusal.capability, "analysis.mixed_signal.discrete_state",
        "{error}"
    );
    assert_eq!(refusal.instance.as_deref(), Some(instance), "{error}");
}

#[test]
fn external_xspice_processes_keep_the_pll_refusal_on_the_mixed_instance() {
    let deck = corpus("c02-pll", "pss");
    let error = Engine::default()
        .run_pss(&deck, PssConfig::new(10e6).with_tstab(20e-6))
        .expect_err("peer divide-by-two process");
    assert_mixed_refusal(error, "xpfd");
}

#[test]
fn the_clocked_filter_holds_its_dc_input_and_keeps_unqualified_linearizations_closed() {
    use rspice_core::{NoAbort, analysis::pac::PacConfig};
    let engine = Engine::default();
    let deck = corpus("c11-sc", "pss");
    let point = engine
        .run_pss_operating_point_with_abort(&deck, PssConfig::new(1e6).with_tstab(10e-6), &NoAbort)
        .expect("a nonoverlapping clock drives the switched capacitor filter");
    let orbit = &point.analysis().result;
    let out = orbit
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .unwrap();
    for &value in &orbit.waveforms[out].values {
        assert!((value - 0.5).abs() < 5e-5, "settled output {value}");
    }
    let pac = PacConfig::new()
        .with_sweep(100., 1e5, 10)
        .with_input_source("vin")
        .with_output_node("out");
    let error = engine
        .run_pac_from_pss_with_abort(&deck, pac, &point, &NoAbort)
        .expect_err("mixed event sensitivity is unqualified");
    assert_mixed_refusal(error, "xclk");
    let error = engine
        .run_pnoise_from_pss_with_abort(&deck, &[100., 1e5], "out", None, None, 3, &point, &NoAbort)
        .expect_err("mixed event noise is unqualified");
    assert_mixed_refusal(error, "xclk");
}
