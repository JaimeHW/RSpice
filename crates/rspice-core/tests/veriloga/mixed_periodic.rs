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
