//! Native XSPICE digital code models pinned against ngspice code-model semantics.

use rspice_core::abort_signal::{AbortSignal, DigitalEventCode, TransientSample};
use rspice_core::analysis::transient::{EventOnlyNetKind, EventTraceSurface};
use rspice_core::engine::{Engine, TransientResult};
use rspice_core::netlist::Netlist;
use rspice_core::xspice::{
    CodeModelRegistry, ParamType, PortConnection, XspiceInstance, register_data_file,
    unregister_data_file,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Unregisters one virtual data file when the test ends. Every XSPICE test shares this
/// executable's registry, so a test removes only the file it registered.
struct RegisteredDataFile(&'static str);

impl Drop for RegisteredDataFile {
    fn drop(&mut self) {
        let _ = unregister_data_file(self.0);
    }
}

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let unique = format!(
        "{}-{}-{}",
        prefix,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos()
    );
    std::env::temp_dir().join(unique)
}

fn transient_node_series<'a>(result: &'a TransientResult, node: &str) -> &'a [f64] {
    let idx = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} missing from {:?}", result.node_names));
    &result.voltages[idx]
}

fn max_between(times: &[f64], values: &[f64], t_start: f64, t_end: f64) -> f64 {
    times
        .iter()
        .zip(values)
        .filter_map(|(&time, &value)| (time >= t_start && time <= t_end).then_some(value))
        .fold(f64::NEG_INFINITY, f64::max)
}

fn min_between(times: &[f64], values: &[f64], t_start: f64, t_end: f64) -> f64 {
    times
        .iter()
        .zip(values)
        .filter_map(|(&time, &value)| (time >= t_start && time <= t_end).then_some(value))
        .fold(f64::INFINITY, f64::min)
}

fn value_near_time(times: &[f64], values: &[f64], target: f64) -> f64 {
    let nearest_delta = times
        .iter()
        .map(|time| (time - target).abs())
        .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
        .unwrap_or_else(|| panic!("no samples for target time {target:e}"));
    assert!(
        nearest_delta <= 1.0e-15,
        "expected sample near {target:e}, nearest delta was {nearest_delta:e}"
    );
    times
        .iter()
        .zip(values)
        .filter_map(|(&time, &value)| {
            ((time - target).abs() <= nearest_delta + f64::EPSILON).then_some(value)
        })
        .next_back()
        .expect("nearest sample exists")
}

fn digital_tokens(result: &TransientResult, node: &str) -> Vec<(f64, String)> {
    result
        .digital_trace_named(node)
        .unwrap_or_else(|| panic!("digital trace {node} missing from {:?}", result.node_names))
        .iter()
        .map(|point| (point.time, point.value.to_ngspice_token()))
        .collect()
}

fn real_event_values(result: &TransientResult, node: &str) -> Vec<(f64, f64)> {
    result
        .real_trace_named(node)
        .unwrap_or_else(|| {
            panic!(
                "real event trace {node} missing from {:?}",
                result.node_names
            )
        })
        .iter()
        .map(|point| (point.time, point.value))
        .collect()
}

#[test]
fn d_pullup_and_d_pulldown_expose_official_load_parameter() {
    let registry = CodeModelRegistry::with_builtins();

    for model_name in ["d_pullup", "d_pulldown"] {
        let model = registry
            .running(model_name)
            .unwrap_or_else(|| panic!("{model_name} is registered"));
        let load = model
            .parameters()
            .iter()
            .find(|param| param.name.eq_ignore_ascii_case("load"))
            .unwrap_or_else(|| panic!("{model_name} must expose official load parameter"));

        assert_eq!(
            load.param_type,
            ParamType::Real,
            "{model_name} load parameter must be real"
        );
        assert!(
            (load.default - 1.0e-12).abs() < f64::EPSILON,
            "{model_name} load default must match ngspice official 1e-12 F, got {}",
            load.default
        );
    }
}

#[test]
fn basic_digital_gates_clamp_delays_below_official_minimum_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();

    for (model_name, connections) in [
        (
            "d_buffer",
            vec![PortConnection::Digital(1), PortConnection::Digital(2)],
        ),
        (
            "d_inverter",
            vec![PortConnection::Digital(1), PortConnection::Digital(2)],
        ),
        (
            "d_and",
            vec![
                PortConnection::DigitalVector(vec![1, 2]),
                PortConnection::Digital(3),
            ],
        ),
        (
            "d_or",
            vec![
                PortConnection::DigitalVector(vec![1, 2]),
                PortConnection::Digital(3),
            ],
        ),
        (
            "d_xor",
            vec![
                PortConnection::DigitalVector(vec![1, 2]),
                PortConnection::Digital(3),
            ],
        ),
        (
            "d_nand",
            vec![
                PortConnection::DigitalVector(vec![1, 2]),
                PortConnection::Digital(3),
            ],
        ),
        (
            "d_nor",
            vec![
                PortConnection::DigitalVector(vec![1, 2]),
                PortConnection::Digital(3),
            ],
        ),
        (
            "d_xnor",
            vec![
                PortConnection::DigitalVector(vec![1, 2]),
                PortConnection::Digital(3),
            ],
        ),
    ] {
        let model = registry
            .running(model_name)
            .unwrap_or_else(|| panic!("{model_name} is registered"));

        for (delay_name, value) in [("rise_delay", 0.0), ("fall_delay", -1.0e-9)] {
            XspiceInstance::new(
                format!("a_{model_name}_{delay_name}_clamp"),
                model.clone(),
                connections.clone(),
                &[(delay_name.to_string(), value)],
                &[],
                &[],
                &[],
            )
            .unwrap_or_else(|err| {
                panic!("{model_name} {delay_name}={value} should clamp like ngspice, got {err}")
            });
        }
    }
}

#[test]
fn d_buffer_clamps_nonpositive_delays_to_official_minimum_in_transient() {
    let result = run_temp_deck(
        "rspice-d-buffer-delay-clamp",
        "0 0s\n1n 1s\n2n 0s\n",
        "\
* d_buffer delay lower-bound clamp oracle
a_src [din] src
a_buf [din] [out] buf
.model src d_source (input_file=\"stim.stim\")
.model buf d_buffer (rise_delay=0 fall_delay=-1n inertial_delay=false)
.end
",
        2.2e-9,
        50.0e-12,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.001e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_buffer rise_delay=0 should clamp to 1ps like ngspice, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 2.001e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_buffer fall_delay below 1ps should clamp to 1ps like ngspice, got {trace:?}"
    );
}

#[test]
fn digital_gate_inputs_honor_ngspice_inverted_port_syntax_end_to_end() {
    let result = run_temp_deck(
        "rspice-digital-inverted-port",
        "0 1s 0s 1s\n",
        "\
* ngspice digital event ports allow per-node inversion with ~
a_src [a b c] src
a_and [a ~b c] [out] gate
.model src d_source (input_file=\"stim.stim\")
.model gate d_and (rise_delay=1p fall_delay=1p)
.end
",
        0.1e-9,
        10.0e-12,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace.iter().any(|(_, token)| token == "1s"),
        "d_and should see [a ~b c] as [1 1 1] and drive high, got {trace:?}"
    );
}

#[test]
fn digital_gate_bare_scalar_inputs_honor_ngspice_inverted_port_syntax_end_to_end() {
    let result = run_temp_deck(
        "rspice-digital-bare-inverted-port",
        "0 1s 0s 1s\n",
        "\
* ngspice MIF ports allow leading ~ on bare digital connections
a_src [a b c] src
a_and a ~b c [out] gate
.model src d_source (input_file=\"stim.stim\")
.model gate d_and (rise_delay=1p fall_delay=1p)
.end
",
        0.1e-9,
        10.0e-12,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace.iter().any(|(_, token)| token == "1s"),
        "d_and should group a ~b c as an inverted digital input vector and drive high, got {trace:?}"
    );
}

#[test]
fn basic_digital_vector_gates_reject_input_vector_below_official_minimum_length_at_construction() {
    let registry = CodeModelRegistry::with_builtins();

    for model_name in ["d_and", "d_or", "d_xor", "d_nand", "d_nor", "d_xnor"] {
        let model = registry
            .running(model_name)
            .unwrap_or_else(|| panic!("{model_name} is registered"));

        let err = XspiceInstance::new(
            format!("a_{model_name}_short_in"),
            model,
            vec![
                PortConnection::DigitalVector(vec![1]),
                PortConnection::Digital(2),
            ],
            &[],
            &[],
            &[],
            &[],
        )
        .expect_err("official digital gate input vector lower bound must be enforced");

        assert!(
            err.to_string().contains("in") && err.to_string().contains("at least 2"),
            "{model_name} one-element input vector should be rejected like ngspice, got {err}"
        );
    }
}

#[test]
fn digital_lookup_and_ram_enforce_official_port_bounds() {
    let registry = CodeModelRegistry::with_builtins();

    let lut = registry.running("d_lut").expect("d_lut is registered");
    let err = XspiceInstance::new(
        "a_d_lut_empty_in",
        lut,
        vec![
            PortConnection::DigitalVector(Vec::new()),
            PortConnection::Digital(1),
        ],
        &[],
        &[("table_values".to_string(), "0".to_string())],
        &[],
        &[],
    )
    .expect_err("official d_lut input vector lower bound must be enforced");
    assert!(
        err.to_string().contains("in") && err.to_string().contains("at least 1"),
        "d_lut empty input vector should be rejected like ngspice, got {err}"
    );

    let ram = registry.running("d_ram").expect("d_ram is registered");
    let err = XspiceInstance::new(
        "a_d_ram_wide_select",
        ram,
        vec![
            PortConnection::DigitalVector(vec![1]),
            PortConnection::DigitalVector(vec![2]),
            PortConnection::DigitalVector(vec![3]),
            PortConnection::Digital(4),
            PortConnection::DigitalVector((5..22).collect()),
        ],
        &[],
        &[],
        &[],
        &[],
    )
    .expect_err("official d_ram select vector upper bound must be enforced");
    assert!(
        err.to_string().contains("select") && err.to_string().contains("at most 16"),
        "d_ram select vector wider than sixteen should be rejected like ngspice, got {err}"
    );
}

#[test]
fn d_ram_accepts_and_clamps_read_delay_below_official_minimum_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();
    let ram = registry.running("d_ram").expect("d_ram is registered");

    for read_delay in [0.0, -1.0e-9] {
        XspiceInstance::new(
            format!("a_d_ram_read_delay_{read_delay:e}"),
            ram.clone(),
            vec![
                PortConnection::DigitalVector(vec![1]),
                PortConnection::DigitalVector(vec![2]),
                PortConnection::DigitalVector(vec![3]),
                PortConnection::Digital(4),
                PortConnection::DigitalVector(vec![5]),
            ],
            &[("read_delay".to_string(), read_delay)],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("d_ram read_delay={read_delay:e} should clamp like ngspice, got {err}")
        });
    }
}

#[test]
fn d_ram_accepts_and_clamps_bounded_integer_params_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();
    let ram = registry.running("d_ram").expect("d_ram is registered");

    for (case, param_name, value) in [
        ("select_low", "select_value", -1.0),
        ("select_high", "select_value", 32768.0),
        ("ic_low", "ic", -1.0),
        ("ic_high", "ic", 3.0),
    ] {
        XspiceInstance::new(
            format!("a_d_ram_{case}"),
            ram.clone(),
            vec![
                PortConnection::DigitalVector(vec![1]),
                PortConnection::DigitalVector(vec![2]),
                PortConnection::DigitalVector(vec![3]),
                PortConnection::Digital(4),
                PortConnection::DigitalVector(vec![5]),
            ],
            &[(param_name.to_string(), value)],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("d_ram {param_name}={value:e} should clamp like ngspice, got {err}")
        });
    }
}

#[test]
fn digital_state_and_bidi_bridge_reject_official_vector_port_bounds_at_construction() {
    let registry = CodeModelRegistry::with_builtins();

    let d_state = registry.running("d_state").expect("d_state is registered");
    let err = XspiceInstance::new(
        "a_d_state_empty_out",
        d_state,
        vec![
            PortConnection::Null,
            PortConnection::Digital(1),
            PortConnection::Null,
            PortConnection::DigitalVector(Vec::new()),
        ],
        &[],
        &[],
        &[],
        &[],
    )
    .expect_err("official d_state output vector lower bound must be enforced");
    assert!(
        err.to_string().contains("out") && err.to_string().contains("at least 1"),
        "d_state empty output vector should be rejected like ngspice, got {err}"
    );

    let bidi = registry
        .running("bidi_bridge")
        .expect("bidi_bridge is registered");
    let err = XspiceInstance::new(
        "a_bidi_empty_a",
        bidi,
        vec![
            PortConnection::AnalogVector(Vec::new()),
            PortConnection::DigitalVector(vec![1]),
            PortConnection::Null,
        ],
        &[],
        &[],
        &[],
        &[],
    )
    .expect_err("official bidi_bridge analog vector lower bound must be enforced");
    assert!(
        err.to_string().contains("a") && err.to_string().contains("at least 1"),
        "bidi_bridge empty analog vector should be rejected like ngspice, got {err}"
    );
}

#[test]
fn bridge_models_accept_and_clamp_timing_below_official_minimum_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();

    let adc = registry
        .running("adc_bridge")
        .expect("adc_bridge is registered");
    for (delay_name, value) in [("rise_delay", 0.0), ("fall_delay", -1.0e-9)] {
        XspiceInstance::new(
            format!("a_adc_{delay_name}"),
            adc.clone(),
            vec![
                PortConnection::AnalogVector(vec![1]),
                PortConnection::DigitalVector(vec![2]),
            ],
            &[(delay_name.to_string(), value)],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("adc_bridge {delay_name}={value:e} should clamp like ngspice, got {err}")
        });
    }

    let dac = registry
        .running("dac_bridge")
        .expect("dac_bridge is registered");
    for (time_name, value) in [("t_rise", 0.0), ("t_fall", -1.0e-9)] {
        XspiceInstance::new(
            format!("a_dac_{time_name}"),
            dac.clone(),
            vec![
                PortConnection::DigitalVector(vec![1]),
                PortConnection::AnalogVector(vec![2]),
            ],
            &[(time_name.to_string(), value)],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("dac_bridge {time_name}={value:e} should clamp like ngspice, got {err}")
        });
    }

    let bidi = registry
        .running("bidi_bridge")
        .expect("bidi_bridge is registered");
    for (param_name, value) in [
        ("t_rise", 0.0),
        ("t_fall", -1.0e-9),
        ("rise_delay", 0.0),
        ("fall_delay", -1.0e-9),
    ] {
        XspiceInstance::new(
            format!("a_bidi_{param_name}"),
            bidi.clone(),
            vec![
                PortConnection::AnalogVector(vec![1]),
                PortConnection::DigitalVector(vec![2]),
                PortConnection::Null,
            ],
            &[(param_name.to_string(), value)],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("bidi_bridge {param_name}={value:e} should clamp like ngspice, got {err}")
        });
    }
}

#[test]
fn bidi_bridge_accepts_and_clamps_resistances_below_official_minimum_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();
    let bidi = registry
        .running("bidi_bridge")
        .expect("bidi_bridge is registered");

    for (param_name, value) in [
        ("r_stl", 0.0),
        ("r_sth", -1.0),
        ("r_low", 0.0),
        ("r_high", -1.0),
    ] {
        XspiceInstance::new(
            format!("a_bidi_{param_name}"),
            bidi.clone(),
            vec![
                PortConnection::AnalogVector(vec![1]),
                PortConnection::DigitalVector(vec![2]),
                PortConnection::Null,
            ],
            &[(param_name.to_string(), value)],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("bidi_bridge {param_name}={value:e} should clamp like ngspice, got {err}")
        });
    }
}

#[test]
fn bidi_bridge_accepts_and_clamps_bounded_integer_params_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();
    let bidi = registry
        .running("bidi_bridge")
        .expect("bidi_bridge is registered");

    for (param_name, value) in [
        ("direction", -1.0),
        ("direction", 3.0),
        ("strength", -1.0),
        ("strength", 3.0),
        ("smooth", -1.0),
        ("smooth", 3.0),
    ] {
        XspiceInstance::new(
            format!("a_bidi_{param_name}_{value:e}"),
            bidi.clone(),
            vec![
                PortConnection::AnalogVector(vec![1]),
                PortConnection::DigitalVector(vec![2]),
                PortConnection::Null,
            ],
            &[(param_name.to_string(), value)],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("bidi_bridge {param_name}={value:e} should clamp like ngspice, got {err}")
        });
    }
}

#[test]
fn adc_and_dac_bridges_use_clamped_timing_minimum_in_transient() {
    let adc_result = run_temp_deck(
        "rspice-adc-bridge-delay-clamp",
        "",
        "\
* adc_bridge delay lower-bound clamp oracle
vin in 0 pulse(0 1 0 1p 1p 1n 2n)
a_adc [in] [dout] adc
.model adc adc_bridge (rise_delay=0 fall_delay=-1n)
.end
",
        1.2e-9,
        100.0e-12,
    );
    let dout = digital_tokens(&adc_result, "dout");
    assert!(
        dout.iter()
            .any(|(time, token)| (*time - 2.0e-12).abs() <= 1.0e-18 && token == "1s"),
        "adc_bridge rise_delay=0 should clamp to 1ps like ngspice, got {dout:?}"
    );
    assert!(
        dout.iter()
            .any(|(time, token)| (*time - 1.003e-9).abs() <= 1.0e-18 && token == "0s"),
        "adc_bridge fall_delay<1ps should clamp to 1ps like ngspice, got {dout:?}"
    );

    let dac_result = run_temp_deck(
        "rspice-dac-bridge-time-clamp",
        "0 0s\n1n 1s\n",
        "\
* dac_bridge transition-time lower-bound clamp oracle
a_src [din] src
a_dac [din] [out] dac
.model src d_source (input_file=\"stim.stim\")
.model dac dac_bridge (out_low=0 out_high=1 out_undef=0.5 t_rise=0 t_fall=-1n)
rload out 0 1k
.end
",
        1.2e-9,
        100.0e-12,
    );
    let out = transient_node_series(&dac_result, "out");
    let at_event = value_near_time(&dac_result.time, out, 1.0e-9);
    let early_after_event = max_between(&dac_result.time, out, 1.001e-9, 1.02e-9);
    assert!(
        at_event.abs() <= 1.0e-3,
        "dac_bridge output should still be low at the digital event time, got {at_event}"
    );
    assert!(
        early_after_event > 0.9,
        "dac_bridge t_rise=0 should clamp to 1ps and reach high just after 1ns, got {early_after_event}"
    );
}

/// `.TRAN ... UIC` skips the analog operating point, not the event-driven
/// side's initialization. ngspice loads every device once at TIME==0 even
/// under MODEUIC, which is the only place a code model reads its own
/// initial-state parameters. Measured against
/// `tests/paranoia/xspice/pll/pll-xspice.cir`, whose `tran ... uic`
/// reference has the unclocked `d_dff ic=2` outputs at `out_undef` and the
/// `d_fdiv` output already high from its first printed row.
#[test]
fn uic_transient_still_initializes_xspice_code_models_at_time_zero() {
    let deck = "\
* UIC must not skip the code models' t=0 initialization
vzero z 0 dc 0
a_adc [z] [d_low] adc
.model adc adc_bridge (in_low=0.5 in_high=0.5)
a_dff d_low d_low d_low d_low d_q d_qn flop
.model flop d_dff (clk_delay=1e-10 set_delay=1e-10 reset_delay=1e-10
+ ic=2 rise_delay=1e-10 fall_delay=1e-10)
a_div d_low d_div fdiv
.model fdiv d_fdiv (div_factor=40 high_cycles=20 i_count=4
+ rise_delay=1e-10 fall_delay=1e-10)
a_dac [d_q d_div] [q div] dac
.model dac dac_bridge (out_low=0 out_high=1 out_undef=0.5
+ t_rise=1e-10 t_fall=1e-10)
rq q 0 1k
rdiv div 0 1k
.tran 1e-11 1e-9 uic
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 1.0e-9, 1.0e-11)
        .expect("transient solves");

    // The first sample past t=0 is a small fraction into the bridge's
    // t_rise, so a bridge that treats the settled digital state as a fresh
    // transition is still near out_low there.
    let first_after_zero = |values: &[f64]| -> f64 {
        result
            .time
            .iter()
            .zip(values)
            .find(|(time, _)| **time > 0.0 && **time <= 2.0e-11)
            .map(|(_, value)| *value)
            .expect("a sample inside the first fifth of t_rise")
    };
    let q_early = first_after_zero(transient_node_series(&result, "q"));
    let div_early = first_after_zero(transient_node_series(&result, "div"));

    assert!(
        (q_early - 0.5).abs() <= 1.0e-9,
        "d_dff ic=2 must start UNKNOWN so the bridge drives out_undef, got {q_early}"
    );
    assert!(
        (div_early - 1.0).abs() <= 1.0e-9,
        "d_fdiv i_count=4 with high_cycles=20 starts high, and the bridge must \
         hold that level rather than ramp into it, got {div_early}"
    );
}

/// One node's operating-point voltage, by deck name.
fn operating_point_voltage(result: &rspice_core::solver::SimulationResult, node: &str) -> f64 {
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} missing from {:?}", result.node_names));
    result.node_voltages[index]
}

/// **D3, the code-model half.** `.op` puts the event-driven side at exactly
/// the state `.tran`'s t=0 initialization puts it in, and no further.
///
/// The deck is the UIC transient's, asked for an operating point instead. Its
/// two D/A outputs are the two things a bridge can be holding at t=0 and
/// neither is a transition: a `d_dff ic=2` that has never been clocked is
/// UNKNOWN, so its bridge drives `out_undef`, and a `d_fdiv i_count=4` with
/// `high_cycles=20` starts high, so its bridge drives `out_high`. An operating
/// point that skipped the code models' initialization would read `out_low` on
/// both — the `0 V` an undriven analog node holds — and one that ran the event
/// wheel past zero would have clocked neither, because the deck's only clock
/// never transitions.
#[test]
fn an_operating_point_holds_the_code_models_time_zero_state() {
    let deck = "\
* the operating point is the code models' t=0 state
vzero z 0 dc 0
a_adc [z] [d_low] adc
.model adc adc_bridge (in_low=0.5 in_high=0.5)
a_dff d_low d_low d_low d_low d_q d_qn flop
.model flop d_dff (clk_delay=1e-10 set_delay=1e-10 reset_delay=1e-10
+ ic=2 rise_delay=1e-10 fall_delay=1e-10)
a_div d_low d_div fdiv
.model fdiv d_fdiv (div_factor=40 high_cycles=20 i_count=4
+ rise_delay=1e-10 fall_delay=1e-10)
a_dac [d_q d_div] [q div] dac
.model dac dac_bridge (out_low=0 out_high=1 out_undef=0.5
+ t_rise=1e-10 t_fall=1e-10)
rq q 0 1k
rdiv div 0 1k
.op
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::default()
        .run_dc_op(&netlist)
        .expect("an operating point with digital code models");

    let q = operating_point_voltage(&result, "q");
    let div = operating_point_voltage(&result, "div");
    assert!(
        (q - 0.5).abs() <= 1.0e-9,
        "d_dff ic=2 is UNKNOWN before any clock, so its bridge holds out_undef, got {q}"
    );
    assert!(
        (div - 1.0).abs() <= 1.0e-9,
        "d_fdiv i_count=4 with high_cycles=20 starts high, so its bridge holds out_high, \
         got {div}"
    );
}

/// **D3, the A/D half.** An operating point evaluates the analog-to-digital
/// bridge against the solved bias, once, and the digital value it produces
/// reaches the D/A on the other side of the chain.
///
/// `out_undef` is the discriminator: a digital net nothing ever wrote is
/// UNKNOWN, and its bridge drives 0.5 V here. So an operating point that
/// answered without evaluating the A/D would read 0.5 V for either input
/// level, and one that evaluated it would read the level the input crossed
/// into. Both input levels are run, because a single one agrees with
/// `out_low` by accident.
#[test]
fn an_operating_point_evaluates_the_analog_to_digital_bridge_at_its_bias() {
    for (input, expected) in [(3.3, 3.3), (0.0, 0.0)] {
        let deck = format!(
            "\
* one A/D conversion at the operating point's own bias
vin in 0 dc {input}
a_adc [in] [din] adc
.model adc adc_bridge (in_low=1.6 in_high=1.7)
a_dac [din] [out] dac
.model dac dac_bridge (out_low=0 out_high=3.3 out_undef=0.5)
rout out 0 10k
.op
.end
"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let result = Engine::default()
            .run_dc_op(&netlist)
            .expect("an operating point with an A/D bridge");
        let out = operating_point_voltage(&result, "out");
        assert!(
            (out - expected).abs() <= 1.0e-9,
            "V(in)={input} must convert once and drive {expected}; 0.5 V means the A/D \
             was never evaluated and the net stayed UNKNOWN, got {out}"
        );
    }
}

/// A `d_fdiv` clock that is already high at t=0 has not risen, so the level
/// standing at t=0 must not be counted the first time the event scheduler
/// re-evaluates the divider. ngspice 46 holds this deck's `d_fdiv` output at
/// ZERO for the whole 20ns run, because its TIME==0 branch never writes the
/// stored input and the constant clock queues no further event.
#[test]
fn fdiv_constant_high_clock_never_counts_an_edge_like_ngspice() {
    let result = run_temp_deck(
        "rspice-fdiv-constant-high-clock",
        "",
        "\
* A clock that never transitions must never advance the divider
vin in 0 dc 1
a_adc [in] [din] adc
.model adc adc_bridge (in_low=0.4 in_high=0.6)
a_div din dout fdiv
.model fdiv d_fdiv (div_factor=2 high_cycles=1 i_count=0
+ rise_delay=1n fall_delay=1n)
.end
",
        20.0e-9,
        1.0e-9,
    );

    let dout = digital_tokens(&result, "dout");
    assert!(
        dout.iter().all(|(_, token)| token == "0s"),
        "a d_fdiv clock held high for the whole run has no rising edge to count, \
         so the output must stay ZERO as it does in ngspice, got {dout:?}"
    );
}

/// The divider's output phase must follow the real clock edges, not a phantom
/// edge synthesized from the t=0 level. Measured against ngspice 46 on this
/// deck, whose divided output first goes high after the ~11ns rising edge and
/// then toggles on every later rising edge. Counting the t=0 level would emit a
/// spurious pulse ~1ns in and invert every transition after it.
#[test]
fn fdiv_clock_high_at_time_zero_keeps_ngspice_output_phase() {
    let result = run_temp_deck(
        "rspice-fdiv-clock-high-at-zero",
        "",
        "\
* Divider phase for a clock that starts high
vin in 0 pulse(1 0 5n 0.01n 0.01n 4.99n 10n)
a_adc [in] [din] adc
.model adc adc_bridge (in_low=0.4 in_high=0.6)
a_div din dout fdiv
.model fdiv d_fdiv (div_factor=2 high_cycles=1 i_count=0
+ rise_delay=1n fall_delay=1n)
.end
",
        45.0e-9,
        0.5e-9,
    );

    let dout = digital_tokens(&result, "dout");
    assert!(
        !dout.iter().any(|(time, _)| *time > 0.0 && *time < 11.0e-9),
        "the clock's first rising edge is at ~11ns, so nothing may drive the \
         divider output before it, got {dout:?}"
    );

    let transitions: Vec<(f64, String)> = dout
        .iter()
        .filter(|(time, _)| *time > 0.0)
        .cloned()
        .collect();
    let expected = [
        (12.0065e-9, "1s"),
        (22.0065e-9, "0s"),
        (32.0065e-9, "1s"),
        (42.0065e-9, "0s"),
    ];
    assert_eq!(
        transitions.len(),
        expected.len(),
        "expected one divided transition per clock rise, got {transitions:?}"
    );
    for ((time, token), (want_time, want_token)) in transitions.iter().zip(expected) {
        assert_eq!(
            token, want_token,
            "divided output phase must match ngspice, got {transitions:?}"
        );
        assert!(
            (time - want_time).abs() <= 0.1e-9,
            "divided transition expected near {want_time}, got {transitions:?}"
        );
    }
}

#[test]
fn adc_bridge_drives_unknown_inside_threshold_window_like_ngspice() {
    let result = run_temp_deck(
        "rspice-adc-bridge-threshold-unknown",
        "",
        "\
* adc_bridge should drive unknown inside the threshold window
vin in 0 pwl(0 1 1n 1 1.001n 0.5)
a_adc [in] [dout] adc
.model adc adc_bridge (in_low=0.1 in_high=0.9 rise_delay=1p fall_delay=1p)
.end
",
        1.2e-9,
        50.0e-12,
    );

    let dout = digital_tokens(&result, "dout");
    assert!(
        dout.iter()
            .any(|(time, token)| *time > 1.0e-9 && *time < 1.05e-9 && token == "Us"),
        "ngspice adc_bridge emits UNKNOWN inside the in_low/in_high window instead of latching the previous state, got {dout:?}"
    );
}

#[test]
fn adc_bridge_initial_output_has_zero_delay_like_ngspice() {
    let result = run_temp_deck(
        "rspice-adc-bridge-initial-zero-delay",
        "",
        "\
* adc_bridge should drive initial TIME=0 output without rise/fall delay
vin in 0 dc 1
a_adc [in] [dout] adc
.model adc adc_bridge (in_low=0.1 in_high=0.9 rise_delay=100p fall_delay=100p)
.end
",
        0.2e-9,
        50.0e-12,
    );

    let dout = digital_tokens(&result, "dout");
    assert!(
        dout.iter()
            .any(|(time, token)| *time == 0.0 && token == "1s"),
        "ngspice adc_bridge sets TIME=0 outputs immediately without rise/fall delay, got {dout:?}"
    );
}

/// Outside a transient analysis ngspice applies a code model's output at
/// once, whatever its delay (xspice/evt/evtload.c:542 EVTprocess_output). A
/// 10 ns d_tristate released at the operating point and enabled at 100 ns
/// prints `1z` at 0 and `1s` at 110 ns in ngspice-46; one enabled at the
/// operating point prints `1s` at 0.
#[test]
fn d_tristate_drives_its_operating_point_output_at_time_zero_like_ngspice() {
    let result = run_temp_deck(
        "rspice-tristate-operating-point",
        "0ns 1s 0s 1s\n100ns 1s 1s 1s\n",
        "\
* d_tristate at the operating point
a_src [a en on] src
.model src d_source (input_file=\"stim.stim\")
a_off a en released tri
a_on a on driven tri
.model tri d_tristate (delay=10n)
.end
",
        200.0e-9,
        1.0e-9,
    );

    let tokens = |node: &str| -> Vec<(f64, String)> {
        digital_tokens(&result, node)
            .into_iter()
            .map(|(time, token)| ((time * 1e15).round() / 1e15, token))
            .collect()
    };
    assert_eq!(
        tokens("released"),
        [(0.0, "1z".to_string()), (110e-9, "1s".to_string())]
    );
    assert_eq!(tokens("driven"), [(0.0, "1s".to_string())]);
}

#[test]
fn digital_oscillators_accept_and_clamp_table_values_outside_official_limits() {
    let registry = CodeModelRegistry::with_builtins();

    let d_osc = registry.running("d_osc").expect("d_osc is registered");
    XspiceInstance::new(
        "a_d_osc_bad_freq",
        d_osc,
        vec![PortConnection::Analog(1), PortConnection::Digital(2)],
        &[],
        &[],
        &[
            ("cntl_array".to_string(), vec![0.0, 1.0]),
            ("freq_array".to_string(), vec![-1.0, 1.0e6]),
        ],
        &[],
    )
    .expect("ngspice accepts and clamps d_osc freq_array values below the official limit");

    let d_pwm = registry.running("d_pwm").expect("d_pwm is registered");
    XspiceInstance::new(
        "a_d_pwm_bad_duty",
        d_pwm,
        vec![PortConnection::Analog(1), PortConnection::Digital(2)],
        &[],
        &[],
        &[
            ("cntl_array".to_string(), vec![-1.0, 1.0]),
            ("dc_array".to_string(), vec![0.0, 1.25]),
        ],
        &[],
    )
    .expect("ngspice accepts and clamps d_pwm dc_array values above the official limit");
}

#[test]
fn oscillator_checkpoint_restores_phase_and_pending_toggles() {
    use rspice_core::engine::{
        TransientCheckpoint, TransientCheckpointEncoding, TransientStartupMode,
    };

    let netlist = Netlist::parse(
        "* internal clocks
vctrl ctrl 0 0.5
aosc ctrl clk osc
apwm ctrl duty pwm
.model osc d_osc (cntl_array=[0 1] freq_array=[400meg 600meg] duty_cycle=0.25)
.model pwm d_pwm (cntl_array=[0 1] dc_array=[0.2 0.8] frequency=500meg)
vz z 0 0
a0 [z z z z z z z] [n0 n1 n2 n3 n4 n5 n6] adc1
.model adc1 adc_bridge(in_low=0.3 in_high=0.7)
a1 [n0 n1 n2 n3 n4 n5 n6] midi nco1
.model nco1 nco(delay=100p mult_factor=1e8)
.end",
    )
    .unwrap();
    let (stop, step) = (10e-9, 100e-12);
    let engine = Engine::default();
    let (whole, checkpoints) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            stop,
            step,
            TransientStartupMode::OperatingPoint,
            &[0.0, 3.7e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    assert_eq!(checkpoints.len(), 2);
    for entry in checkpoints {
        let bytes = entry
            .checkpoint
            .to_bytes(TransientCheckpointEncoding::Packed)
            .unwrap();
        let image = TransientCheckpoint::from_bytes(&bytes).unwrap();
        let (suffix, _) = engine
            .run_tran_resume_with_abort(&netlist, &image, stop, step, &rspice_core::NoAbort)
            .unwrap();
        for node in ["clk", "duty", "midi"] {
            let after = |result: &TransientResult| {
                digital_tokens(result, node)
                    .into_iter()
                    .filter(|(time, _)| *time > image.time)
                    .collect::<Vec<_>>()
            };
            let expected = after(&whole);
            assert!(expected.len() >= 4, "{node}: {expected:?}");
            assert_eq!(after(&suffix), expected, "{node}");
        }
    }
}

#[test]
fn digital_oscillators_accept_and_clamp_initial_phase_outside_official_limits() {
    let registry = CodeModelRegistry::with_builtins();

    for model_name in ["d_osc", "d_pwm"] {
        let model = registry
            .running(model_name)
            .unwrap_or_else(|| panic!("{model_name} is registered"));
        for phase in [-270.0, 720.0] {
            XspiceInstance::new(
                format!("a_{model_name}_{phase}"),
                model.clone(),
                vec![PortConnection::Analog(1), PortConnection::Digital(2)],
                &[("init_phase".to_string(), phase)],
                &[],
                &[],
                &[],
            )
            .unwrap_or_else(|err| {
                panic!("{model_name} must clamp init_phase={phase} like ngspice: {err}")
            });
        }
    }

    let result = run_temp_deck(
        "rspice-d-osc-init-phase-clamp",
        "",
        "\
* d_osc clamps init_phase below the official lower bound before timing
vctrl ctrl 0 0
aosc ctrl [out] osc
.model osc d_osc (cntl_array=[0 1] freq_array=[1g 1g] duty_cycle=0.25 init_phase=-270)
.end
",
        0.8e-9,
        50.0e-12,
    );
    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 0.25e-9).abs() <= 1.0e-18 && token == "1s"),
        "ngspice clamps init_phase=-270 to -180, so d_osc first rises at 0.25ns; got {trace:?}"
    );
    assert!(
        !trace
            .iter()
            .any(|(time, token)| (*time - 0.5e-9).abs() <= 1.0e-18 && token == "1s"),
        "unclamped init_phase=-270 would rise at 0.5ns; got {trace:?}"
    );
}

#[test]
fn d_osc_accepts_and_clamps_duty_cycle_outside_official_limits() {
    let registry = CodeModelRegistry::with_builtins();
    let model = registry.running("d_osc").expect("d_osc is registered");

    for duty in [-0.25, 1.2] {
        XspiceInstance::new(
            format!("a_d_osc_{duty}"),
            model.clone(),
            vec![PortConnection::Analog(1), PortConnection::Digital(2)],
            &[("duty_cycle".to_string(), duty)],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| panic!("d_osc must clamp duty_cycle={duty} like ngspice: {err}"));
    }

    let result = run_temp_deck(
        "rspice-d-osc-duty-cycle-clamp",
        "",
        "\
* d_osc clamps duty_cycle below the official lower bound before timing
vctrl ctrl 0 0
aosc ctrl [out] osc
.model osc d_osc (cntl_array=[0 1] freq_array=[1g 1g] duty_cycle=-0.25 init_phase=0)
.end
",
        1.2e-9,
        50.0e-12,
    );
    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 0.999_999e-9).abs() <= 1.0e-18 && token == "1s"),
        "ngspice clamps duty_cycle=-0.25 to 1e-6, so d_osc rises at 0.999999ns; got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.0e-9).abs() <= 1.0e-18 && token == "0s"),
        "ngspice clamps duty_cycle=-0.25 to 1e-6, so d_osc falls again at 1ns; got {trace:?}"
    );
}

#[test]
fn d_pwm_accepts_and_clamps_frequency_below_official_limit() {
    let registry = CodeModelRegistry::with_builtins();
    let model = registry.running("d_pwm").expect("d_pwm is registered");

    for frequency in [-1.0, 0.0] {
        XspiceInstance::new(
            format!("a_d_pwm_{frequency}"),
            model.clone(),
            vec![PortConnection::Analog(1), PortConnection::Digital(2)],
            &[("frequency".to_string(), frequency)],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("d_pwm must clamp frequency={frequency} to 1e-6 like ngspice: {err}")
        });
    }

    let result = run_temp_deck(
        "rspice-d-pwm-frequency-clamp",
        "",
        "\
* d_pwm clamps frequency below the official lower bound before timing
vctrl ctrl 0 0
apwm ctrl [out] pwm
.model pwm d_pwm (cntl_array=[-1 1] dc_array=[0.25 0.75] frequency=-1 init_phase=0)
.end
",
        1.0e-9,
        50.0e-12,
    );
    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| *time == 0.0 && token.starts_with('0')),
        "ngspice keeps d_pwm low at t=0 after clamping frequency=-1 to 1e-6; got {trace:?}"
    );
    assert!(
        !trace.iter().any(|(_, token)| token.starts_with('1')),
        "ngspice produces no high d_pwm transition within 1ns after clamping frequency=-1 to 1e-6; got {trace:?}"
    );
}

#[test]
fn digital_oscillators_accept_and_ignore_unused_compat_delays_outside_official_limits() {
    let registry = CodeModelRegistry::with_builtins();

    for model_name in ["d_osc", "d_pwm"] {
        let model = registry
            .running(model_name)
            .unwrap_or_else(|| panic!("{model_name} is registered"));

        for delay_name in ["rise_delay", "fall_delay"] {
            XspiceInstance::new(
                format!("a_{model_name}_{delay_name}"),
                model.clone(),
                vec![PortConnection::Analog(1), PortConnection::Digital(2)],
                &[(delay_name.to_string(), -1.0)],
                &[],
                &[],
                &[],
            )
            .unwrap_or_else(|err| {
                panic!("{model_name} must clamp unused {delay_name}=-1 like ngspice: {err}")
            });
        }
    }

    let osc_result = run_temp_deck(
        "rspice-d-osc-unused-compat-delay-clamp",
        "",
        "\
* d_osc accepts negative unused compatibility delays and ignores them for timing
vctrl ctrl 0 0
aosc ctrl [out] osc
.model osc d_osc (cntl_array=[0 1] freq_array=[1g 1g] duty_cycle=0.25 init_phase=0 rise_delay=-1 fall_delay=-2)
.end
",
        1.1e-9,
        50.0e-12,
    );
    let osc_trace = digital_tokens(&osc_result, "out");
    assert!(
        osc_trace
            .iter()
            .any(|(time, token)| (*time - 0.75e-9).abs() <= 1.0e-18 && token == "1s"),
        "ngspice ignores d_osc rise_delay/fall_delay for timing, so it rises at 0.75ns; got {osc_trace:?}"
    );
    assert!(
        osc_trace
            .iter()
            .any(|(time, token)| (*time - 1.0e-9).abs() <= 1.0e-18 && token == "0s"),
        "ngspice ignores d_osc rise_delay/fall_delay for timing, so it falls at 1ns; got {osc_trace:?}"
    );

    let pwm_result = run_temp_deck(
        "rspice-d-pwm-unused-compat-delay-clamp",
        "",
        "\
* d_pwm accepts negative unused compatibility delays and ignores them for timing
vctrl ctrl 0 0
apwm ctrl [out] pwm
.model pwm d_pwm (cntl_array=[-1 1] dc_array=[0.25 0.75] frequency=1g init_phase=0 rise_delay=-1 fall_delay=-2)
.end
",
        1.1e-9,
        50.0e-12,
    );
    let pwm_trace = digital_tokens(&pwm_result, "out");
    assert!(
        pwm_trace
            .iter()
            .any(|(time, token)| (*time - 0.5e-9).abs() <= 1.0e-18 && token == "1s"),
        "ngspice ignores d_pwm rise_delay/fall_delay for timing, so it rises at 0.5ns; got {pwm_trace:?}"
    );
    assert!(
        pwm_trace
            .iter()
            .any(|(time, token)| (*time - 1.0e-9).abs() <= 1.0e-18 && token == "0s"),
        "ngspice ignores d_pwm rise_delay/fall_delay for timing, so it falls at 1ns; got {pwm_trace:?}"
    );
}

#[test]
fn nco_registers_official_example_model_and_enforces_seven_bit_input() {
    let registry = CodeModelRegistry::with_builtins();
    let nco = registry.running("nco").expect("nco is registered");

    XspiceInstance::new(
        "a_nco",
        nco.clone(),
        vec![
            PortConnection::DigitalVector(vec![1, 2, 3, 4, 5, 6, 7]),
            PortConnection::Digital(8),
        ],
        &[("delay".to_string(), 1.0e-15)],
        &[],
        &[],
        &[],
    )
    .expect("official nco accepts exactly seven digital input bits");

    let err = XspiceInstance::new(
        "a_nco_short",
        nco.clone(),
        vec![
            PortConnection::DigitalVector(vec![1, 2, 3, 4, 5, 6]),
            PortConnection::Digital(8),
        ],
        &[],
        &[],
        &[],
        &[],
    )
    .expect_err("official nco input vector must require seven bits");
    assert!(
        err.to_string().contains("expects at least 7"),
        "short nco input vector should be rejected by the official port bound, got {err}"
    );

    let err = XspiceInstance::new(
        "a_nco_bad_delay",
        nco,
        vec![
            PortConnection::DigitalVector(vec![1, 2, 3, 4, 5, 6, 7]),
            PortConnection::Digital(8),
        ],
        &[("delay".to_string(), 0.0)],
        &[],
        &[],
        &[],
    )
    .expect_err("official nco delay lower bound must be enforced");
    assert!(
        err.to_string().contains("below minimum 0.000000000000001"),
        "nco delay=0 should be rejected by the official 1e-15 lower bound, got {err}"
    );
}

#[test]
fn nco_transient_toggles_from_midi_note_zero_like_ngspice_example() {
    let result = run_temp_deck(
        "rspice-nco-note-zero",
        "0 0s 0s 0s 0s 0s 0s 0s\n",
        "\
* XSPICE nco example model: 7-bit MIDI note 0, scaled up for a short regression
a_src [b6 b5 b4 b3 b2 b1 b0] src
a_nco [b6 b5 b4 b3 b2 b1 b0] [out] osc
.model src d_source (input_file=\"stim.stim\")
.model osc nco (mult_factor=1e9 delay=2p)
.end
",
        260.0e-12,
        5.0e-12,
    );
    let trace = digital_tokens(&result, "out");
    let half_period = 1.0 / (8.17578e9);
    let first_high = half_period + 2.0e-12;
    let first_low = 2.0 * half_period + 2.0e-12;

    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - first_high).abs() <= 2.0e-15 && token == "1s"),
        "nco should drive high at half-period plus delay ({first_high:e}); got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - first_low).abs() <= 2.0e-15 && token == "0s"),
        "nco should drive low at the next half-period plus delay ({first_low:e}); got {trace:?}"
    );
}

#[test]
fn digital_oscillators_reject_table_vectors_below_official_minimum_length() {
    let registry = CodeModelRegistry::with_builtins();

    let d_osc = registry.running("d_osc").expect("d_osc is registered");
    let err = XspiceInstance::new(
        "a_d_osc_short_table",
        d_osc,
        vec![PortConnection::Analog(1), PortConnection::Digital(2)],
        &[],
        &[],
        &[
            ("cntl_array".to_string(), vec![0.0]),
            ("freq_array".to_string(), vec![1.0e6]),
        ],
        &[],
    )
    .expect_err("official d_osc table vector lower bound must be enforced");

    assert!(
        err.to_string().contains("at least 2"),
        "d_osc one-point tables should be rejected like ngspice, got {err}"
    );

    let d_pwm = registry.running("d_pwm").expect("d_pwm is registered");
    let err = XspiceInstance::new(
        "a_d_pwm_short_table",
        d_pwm,
        vec![PortConnection::Analog(1), PortConnection::Digital(2)],
        &[],
        &[],
        &[
            ("cntl_array".to_string(), vec![-1.0]),
            ("dc_array".to_string(), vec![0.5]),
        ],
        &[],
    )
    .expect_err("official d_pwm table vector lower bound must be enforced");

    assert!(
        err.to_string().contains("at least 2"),
        "d_pwm one-point tables should be rejected like ngspice, got {err}"
    );
}

#[test]
fn digital_lookup_delays_clamp_below_official_minimum_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();
    let d_lut = registry.running("d_lut").expect("d_lut is registered");

    for (delay_name, value) in [("rise_delay", 0.0), ("fall_delay", -1.0e-9)] {
        XspiceInstance::new(
            format!("a_lut_{delay_name}_clamp"),
            d_lut.clone(),
            vec![
                PortConnection::DigitalVector(vec![1]),
                PortConnection::Digital(2),
            ],
            &[(delay_name.to_string(), value)],
            &[("table_values".to_string(), "01".to_string())],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("d_lut {delay_name}={value} should clamp like ngspice, got {err}")
        });
    }

    let d_genlut = registry
        .running("d_genlut")
        .expect("d_genlut is registered");
    for (delay_name, value) in [("rise_delay", 0.0), ("fall_delay", -1.0e-9)] {
        XspiceInstance::new(
            format!("a_genlut_{delay_name}_clamp"),
            d_genlut.clone(),
            vec![
                PortConnection::DigitalVector(vec![1, 2]),
                PortConnection::DigitalVector(vec![3]),
            ],
            &[],
            &[("table_values".to_string(), "0000".to_string())],
            &[(delay_name.to_string(), vec![value])],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("d_genlut {delay_name}=[{value}] should clamp like ngspice, got {err}")
        });
    }
}

#[test]
fn digital_lookup_models_use_clamped_delay_minimum_in_transient() {
    let result = run_temp_deck(
        "rspice-digital-lookup-delay-clamp",
        "0 0s\n1n 1s\n2n 0s\n",
        "\
* d_lut and d_genlut delay lower-bound clamp oracle
a_src [din] src
a_lut [din] [lutout] lut
a_gen [din] [genout] gen
.model src d_source (input_file=\"stim.stim\")
.model lut d_lut (table_values=\"01\" rise_delay=0 fall_delay=-1n)
.model gen d_genlut (table_values=\"01\" rise_delay=[0] fall_delay=[-1n])
.end
",
        2.2e-9,
        50.0e-12,
    );

    for node in ["lutout", "genout"] {
        let trace = digital_tokens(&result, node);
        assert!(
            trace
                .iter()
                .any(|(time, token)| (*time - 1.001e-9).abs() <= 1.0e-18 && token == "1s"),
            "{node} rise delay should clamp to 1ps like ngspice, got {trace:?}"
        );
        assert!(
            trace
                .iter()
                .any(|(time, token)| (*time - 2.001e-9).abs() <= 1.0e-18 && token == "0s"),
            "{node} fall delay should clamp to 1ps like ngspice, got {trace:?}"
        );
    }
}

fn parse_file(path: &Path) -> Netlist {
    Netlist::parse_file(path).unwrap_or_else(|err| panic!("deck parses: {err}"))
}

fn run_temp_deck(
    prefix: &str,
    stimulus: &str,
    deck: &str,
    tstop: f64,
    max_step: f64,
) -> TransientResult {
    let dir = unique_temp_dir(prefix);
    fs::create_dir_all(&dir).expect("create temp d_source fixture dir");
    fs::write(dir.join("stim.stim"), stimulus).expect("write d_source stimulus");
    let deck_path = dir.join("deck.cir");
    fs::write(&deck_path, deck).expect("write d_source deck");
    let netlist = parse_file(&deck_path);
    let result = Engine::default()
        .run_tran(&netlist, tstop, max_step)
        .expect("transient solves");
    let _ = fs::remove_dir_all(dir);
    result
}

#[test]
fn d_source_reads_registered_virtual_data_file_and_invalidates_cache_on_replace() {
    let _file = RegisteredDataFile("virtual://d_source/stim");

    let deck = "\
* d_source virtual data file
a_src [d] src
a_dac [d] [out] dac
.model src d_source (input_file=\"virtual://d_source/stim\")
.model dac dac_bridge (out_low=0 out_high=5 out_undef=2.5 t_rise=1p t_fall=1p)
rload out 0 1k
.end
";

    register_data_file("virtual://d_source/stim", "0 0s\n1n 1s\n")
        .expect("register first virtual d_source data");
    let netlist = Netlist::parse(deck).expect("deck parses");
    let first = Engine::default()
        .run_tran(&netlist, 1.5e-9, 100.0e-12)
        .expect("first transient solves");
    let first_out = transient_node_series(&first, "out");
    assert!(
        max_between(&first.time, first_out, 1.1e-9, 1.5e-9) > 4.9,
        "first virtual d_source data should drive the DAC high"
    );

    register_data_file("virtual://d_source/stim", "0 0s\n1n 0s\n")
        .expect("replace virtual d_source data");
    let second = Engine::default()
        .run_tran(&netlist, 1.5e-9, 100.0e-12)
        .expect("second transient solves");
    let second_out = transient_node_series(&second, "out");
    assert!(
        max_between(&second.time, second_out, 1.1e-9, 1.5e-9) < 0.1,
        "replaced virtual d_source data should invalidate cached rows"
    );
}

#[test]
fn d_source_native_file_cache_invalidates_same_length_rewrites() {
    let dir = unique_temp_dir("rspice-d-source-native-cache");
    fs::create_dir_all(&dir).expect("create d_source native cache fixture dir");
    let stim_path = dir.join("stim.stim");
    let fixed_modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let fixed_times = fs::FileTimes::new().set_modified(fixed_modified);

    fs::write(&stim_path, "0 0s\n1n 1s\n").expect("write first native d_source data");
    fs::File::options()
        .write(true)
        .open(&stim_path)
        .expect("open first native d_source data")
        .set_times(fixed_times)
        .expect("pin first native d_source mtime");

    let deck_path = dir.join("deck.cir");
    fs::write(
        &deck_path,
        "\
* d_source native cache invalidation
a_src [d] src
a_dac [d] [out] dac
.model src d_source (input_file=\"stim.stim\")
.model dac dac_bridge (out_low=0 out_high=5 out_undef=2.5 t_rise=1p t_fall=1p)
rload out 0 1k
.end
",
    )
    .expect("write d_source native cache deck");
    let netlist = parse_file(&deck_path);

    let first = Engine::default()
        .run_tran(&netlist, 1.5e-9, 100.0e-12)
        .expect("first native-cache transient solves");
    let first_out = transient_node_series(&first, "out");
    assert!(
        max_between(&first.time, first_out, 1.1e-9, 1.5e-9) > 4.9,
        "first native d_source data should drive the DAC high"
    );

    fs::write(&stim_path, "0 0s\n1n 0s\n").expect("rewrite same-length native d_source data");
    fs::File::options()
        .write(true)
        .open(&stim_path)
        .expect("open rewritten native d_source data")
        .set_times(fixed_times)
        .expect("pin rewritten native d_source mtime");
    let second = Engine::default()
        .run_tran(&netlist, 1.5e-9, 100.0e-12)
        .expect("second native-cache transient solves");
    let second_out = transient_node_series(&second, "out");
    let _ = fs::remove_dir_all(dir);

    assert!(
        max_between(&second.time, second_out, 1.1e-9, 1.5e-9) < 0.1,
        "same-length native d_source rewrite with unchanged mtime must invalidate cached rows"
    );
}

#[test]
fn d_source_accepts_unbounded_negative_input_load_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();
    let model = registry
        .running("d_source")
        .expect("d_source is registered");

    XspiceInstance::new(
        "a_d_source_negative_input_load",
        model,
        vec![PortConnection::DigitalVector(vec![1])],
        &[("input_load".to_string(), -1.0e-12)],
        &[],
        &[],
        &[],
    )
    .expect("ngspice accepts negative d_source input_load at construction");
}

#[test]
fn d_source_drives_dac_bridge_from_stimulus_file_like_ngspice() {
    let result = run_temp_deck(
        "rspice-d-source",
        "0 0s\n1n 1s\n2n 0s\n",
        "\
* d_source to dac_bridge oracle
a_src [d] src
a_dac [d] [out] dac
.model src d_source (input_file=\"stim.stim\")
.model dac dac_bridge (out_low=0 out_high=5 out_undef=2.5 t_rise=1p t_fall=1p)
rload out 0 1k
.end
",
        3.0e-9,
        100.0e-12,
    );
    let out = transient_node_series(&result, "out");

    assert!(
        out.first().copied().unwrap_or(f64::NAN).abs() < 0.1,
        "d_source t=0 vector should initialize dac low like ngspice, got {:?}",
        out.first()
    );
    let high_window_max = max_between(&result.time, out, 1.15e-9, 1.9e-9);
    assert!(
        high_window_max > 4.9,
        "d_source 1ns event should drive dac high like ngspice, max={high_window_max}"
    );
    let low_window_min = min_between(&result.time, out, 2.15e-9, 3.0e-9);
    assert!(
        low_window_min < 0.1,
        "d_source 2ns event should drive dac low like ngspice, min={low_window_min}"
    );
}

#[test]
fn dac_bridge_omitted_out_undef_uses_midpoint_when_levels_specified_like_ngspice() {
    let result = run_temp_deck(
        "rspice-dac-out-undef-midpoint",
        "0 Us\n",
        "\
* dac_bridge computes omitted out_undef from explicit output levels
a_src [d] src
a_dac [d] [out] dac
.model src d_source (input_file=\"stim.stim\")
.model dac dac_bridge (out_low=0 out_high=5 t_rise=1p t_fall=1p)
rload out 0 1k
.end
",
        100.0e-12,
        10.0e-12,
    );

    let out = transient_node_series(&result, "out");
    let initial = out.first().copied().unwrap_or(f64::NAN);
    assert!(
        (initial - 2.5).abs() < 1.0e-6,
        "ngspice dac_bridge uses midpoint out_undef when out_low/out_high are provided and out_undef is omitted, got {initial}"
    );
}

#[test]
fn dac_bridge_reversed_output_levels_step_like_ngspice_source() {
    let result = run_temp_deck(
        "rspice-dac-reversed-levels",
        "0 0s\n1n 1s\n",
        "\
* dac_bridge reversed output levels follow ngspice signed-slope branches
a_src [d] src
a_dac [d] [out] dac
.model src d_source (input_file=\"stim.stim\")
.model dac dac_bridge (out_low=5 out_high=0 out_undef=2.5 t_rise=1n t_fall=1n)
rload out 0 1k
.end
",
        1.4e-9,
        0.2e-9,
    );

    let out = transient_node_series(&result, "out");
    let before_event = max_between(&result.time, out, 0.0, 0.99e-9);
    let after_event = min_between(&result.time, out, 1.01e-9, 1.4e-9);
    assert!(
        (before_event - 5.0).abs() < 1.0e-9,
        "reversed-level dac_bridge should hold ZERO at out_low before the event, got {before_event}"
    );
    assert!(
        after_event.abs() < 1.0e-9,
        "ngspice source branches step reversed-level ONE output to out_high instead of ramping, got {after_event}"
    );
}

#[test]
fn d_source_equal_timepoints_return_only_initial_state_like_ngspice() {
    let dir = unique_temp_dir("rspice-d-source-equal-timepoints");
    fs::create_dir_all(&dir).expect("create d_source fixture dir");
    fs::write(dir.join("stim.stim"), "0 0s\n1n 1s\n1n 0s\n").expect("write d_source stimulus");
    let deck_path = dir.join("deck.cir");
    fs::write(
        &deck_path,
        "\
* d_source duplicate timepoint oracle
a_src [d] src
a_dac [d] [out] dac
.model src d_source (input_file=\"stim.stim\")
.model dac dac_bridge (out_low=0 out_high=1 out_undef=0.5 t_rise=1p t_fall=1p)
rload out 0 1k
.end
",
    )
    .expect("write d_source deck");

    let netlist = parse_file(&deck_path);
    let result = Engine::default()
        .run_tran(&netlist, 2.0e-9, 100.0e-12)
        .expect("ngspice logs malformed d_source data and returns only the initial state");
    let _ = fs::remove_dir_all(dir);
    let out = transient_node_series(&result, "out");
    assert!(
        out.iter().all(|value| value.abs() < 1.0e-9),
        "malformed d_source should leave dac_bridge at the zero-initialized source state, got {out:?}"
    );
}

#[test]
fn d_source_negative_first_timepoint_stays_unknown_like_ngspice() {
    let result = run_temp_deck(
        "rspice-d-source-negative-first-timepoint",
        "-1n 1s\n1n 0s\n",
        "\
* d_source negative first timepoint oracle
a_src [d] src
.model src d_source (input_file=\"stim.stim\")
.end
",
        1.5e-9,
        100.0e-12,
    );

    let trace = digital_tokens(&result, "d");
    assert!(
        trace
            .iter()
            .any(|(time, token)| *time == 0.0 && token == "Uu"),
        "ngspice leaves d_source unknown when the first stimulus row is negative, got {trace:?}"
    );
    assert!(
        !trace
            .iter()
            .any(|(time, token)| *time > 0.0 && token != "Uu"),
        "ngspice never advances past a negative first d_source row, got {trace:?}"
    );
}

#[test]
fn d_source_indented_star_rows_return_only_initial_state_like_ngspice() {
    let dir = unique_temp_dir("rspice-d-source-indented-star");
    fs::create_dir_all(&dir).expect("create d_source fixture dir");
    fs::write(dir.join("stim.stim"), "0 0s\n * indented comment\n1n 1s\n")
        .expect("write d_source stimulus");
    let deck_path = dir.join("deck.cir");
    fs::write(
        &deck_path,
        "\
* d_source column-zero comment oracle
a_src [d] src
.model src d_source (input_file=\"stim.stim\")
.end
",
    )
    .expect("write d_source deck");

    let netlist = parse_file(&deck_path);
    Engine::default()
        .run_tran(&netlist, 1.5e-9, 100.0e-12)
        .expect("ngspice logs malformed d_source rows and returns only the initial state");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn d_source_nonofficial_digital_token_aliases_return_only_initial_state_like_ngspice() {
    for token in ["us", "Xs", "1S", "Z"] {
        let dir = unique_temp_dir(&format!("rspice-d-source-token-{token}"));
        fs::create_dir_all(&dir).expect("create d_source fixture dir");
        fs::write(dir.join("stim.stim"), format!("0 {token}\n")).expect("write d_source stimulus");
        let deck_path = dir.join("deck.cir");
        fs::write(
            &deck_path,
            "\
* d_source exact token oracle
a_src [d] src
.model src d_source (input_file=\"stim.stim\")
.end
",
        )
        .expect("write d_source deck");

        let netlist = parse_file(&deck_path);
        Engine::default()
            .run_tran(&netlist, 0.2e-9, 100.0e-12)
            .unwrap_or_else(|err| {
                panic!(
                    "ngspice logs invalid d_source token alias {token} and returns only the initial state: {err}"
                )
            });
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn d_source_applies_suffix_after_exponent_in_times_like_ngspice() {
    let result = run_temp_deck(
        "rspice-d-source-time-exponent-suffix",
        "0 0s\n1e3p 1s\n",
        "\
* d_source time numeric conversion oracle
a_src [d] src
.model src d_source (input_file=\"stim.stim\")
.end
",
        1.4e-9,
        100.0e-12,
    );

    let trace = digital_tokens(&result, "d");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.0e-9).abs() <= 1.0e-18 && token == "1s"),
        "ngspice converts d_source time token 1e3p to 1 ns, got {trace:?}"
    );
}

#[test]
fn d_source_accepts_cnvgettok_separators_like_ngspice() {
    let result = run_temp_deck(
        "rspice-d-source-cnv-separators",
        "0=0s\n(1n,1s)\n",
        "\
* d_source CNVgettok separator oracle
a_src [d] src
.model src d_source (input_file=\"stim.stim\")
.end
",
        1.4e-9,
        100.0e-12,
    );

    let trace = digital_tokens(&result, "d");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.0e-9).abs() <= 1.0e-18 && token == "1s"),
        "ngspice d_source tokenizes '=(), ' separators in stimulus files, got {trace:?}"
    );
}

#[test]
fn adc_and_dac_bridges_support_vectors_and_official_defaults() {
    let deck = "\
* vector adc/dac bridge defaults
vlow ain0 0 dc 0.05
vhigh ain1 0 dc 0.95
aadc [ain0 ain1] [d0 d1] adc
adac [d0 d1] [out0 out1] dac
.model adc adc_bridge (rise_delay=1p fall_delay=1p)
.model dac dac_bridge (t_rise=1p t_fall=1p)
r0 out0 0 1k
r1 out1 0 1k
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 1.0e-9, 100.0e-12)
        .expect("transient solves");

    let out0 = transient_node_series(&result, "out0");
    let out1 = transient_node_series(&result, "out1");
    assert!(
        out0.last().copied().unwrap_or(f64::NAN).abs() < 1.0e-9,
        "ADC vector low bit should drive DAC default low level 0 V, got {:?}",
        out0.last()
    );
    assert!(
        (out1.last().copied().unwrap_or(f64::NAN) - 1.0).abs() < 1.0e-9,
        "ADC vector high bit should drive DAC official default high level 1 V, got {:?}",
        out1.last()
    );
}

#[test]
fn d_source_records_digital_event_trace() {
    let result = run_temp_deck(
        "rspice-d-source-trace",
        "0 0s\n1n 1s\n2n Uu\n",
        "\
* d_source digital trace oracle
a_src [d] src
.model src d_source (input_file=\"stim.stim\")
.end
",
        2.5e-9,
        100.0e-12,
    );

    let trace = digital_tokens(&result, "d");
    assert!(
        trace
            .iter()
            .any(|(time, token)| *time == 0.0 && token == "0s"),
        "missing t=0 0s digital event in {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.0e-9).abs() <= 1.0e-18 && token == "1s"),
        "missing t=1ns 1s digital event in {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 2.0e-9).abs() <= 1.0e-18 && token == "Uu"),
        "missing t=2ns Uu digital event in {trace:?}"
    );
}

#[test]
fn event_projection_holds_digital_and_real_levels_until_their_committed_clocks() {
    use rspice_core::execution::{ProjectionValues, transient_projection_signals};

    let before_digital = 1e-9 - 5e-19;
    let before_real = 1.1e-9 - 5e-19;
    let result = run_temp_deck(
        "rspice-event-projection",
        "0 0s\n1n 1s\n",
        &format!(
            "event holds\nV1 x 0 PWL(0 0 {before_digital:e} 1 {before_real:e} 0)\nRx x 0 1k\n\
             a_src [din] src\na_d2r [din] r d2r\n.model src d_source (input_file=\"stim.stim\")\n\
             .model d2r d_to_real (zero=-1 one=2 delay=100p)\n.end"
        ),
        1.3e-9,
        25e-12,
    );
    let signals = transient_projection_signals(&result).unwrap();
    for (name, before, old, new) in [
        ("D(din)", before_digital, 0., 1.),
        ("E(r)", before_real, -1., 2.),
    ] {
        let signal = signals
            .iter()
            .find(|s| s.descriptor().display_name().eq_ignore_ascii_case(name))
            .unwrap();
        let ProjectionValues::Real(samples) = signal.values() else {
            panic!("{name} should be a real column");
        };
        let prior = result.time.iter().position(|&t| t == before).unwrap();
        assert_eq!(samples[prior], old, "{name}");
        assert_eq!(samples.last(), Some(&new), "{name}");
    }
}

#[test]
fn zero_real_outputs_are_known_at_start_and_after_restart() {
    use rspice_core::engine::TransientStartupMode;

    let netlist = Netlist::parse(
        "* initial real values
V1 in 0 PULSE(0 1 1n 100p 100p 3n 6n)
R1 in 0 1k
V0 low 0 0
R0 low 0 1k
a_adc [in] [d] adc
a_conv [d] r conv
a_zero [d] held fixed
a_zero2 [d] held fixed
a_observe low observed sense
a_gain r gain rg
a_read reader spare rg
a_hidden [d] hidden fixed
.model adc adc_bridge (in_low=0.25 in_high=0.75 rise_delay=50p fall_delay=50p)
.model conv d_to_real (delay=100p)
.model fixed d_to_real (zero=0 one=0)
.model sense v_to_real
.model rg real_gain (gain=2 delay=50p)
.esave r held gain observed reader
.tran 25p 2n
.meas tran edge WHEN E(r)=0.25 RISE=1
.end",
    )
    .unwrap();
    let engine = Engine::default();
    let (stop, step) = (2e-9, 25e-12);
    let (whole, checkpoints) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            stop,
            step,
            TransientStartupMode::OperatingPoint,
            &[0.75e-9, 1.5e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    let check = |result: &TransientResult, start: f64, level: f64| {
        assert_eq!(result.real_traces.len(), 4);
        assert!(result.real_trace_named("hidden").is_none());
        assert!(result.real_trace_named("reader").is_none());
        for node in ["observed", "held"] {
            assert_eq!(real_event_values(result, node), [(start, 0.0)]);
        }
        assert_eq!(real_event_values(result, "r")[0], (start, level));
        assert_eq!(real_event_values(result, "gain")[0], (start, 2.0 * level));
    };
    check(&whole, 0.0, 0.0);
    let measurements = rspice_core::analysis::evaluate_tran_measurements(&netlist, &whole);
    assert_eq!(
        measurements[0].value,
        Some(real_event_values(&whole, "r")[1].0)
    );
    assert_eq!(checkpoints.len(), 2);
    for entry in checkpoints {
        let image = &entry.checkpoint;
        let (suffix, _) = engine
            .run_tran_resume_with_abort(&netlist, image, stop, step, &rspice_core::NoAbort)
            .unwrap();
        check(
            &suffix,
            image.time,
            if image.time < 1e-9 { 0.0 } else { 1.0 },
        );
    }
}

#[test]
fn real_event_nodes_record_committed_transient_trace() {
    let result = run_temp_deck(
        "rspice-real-event-trace",
        "0 0s\n1n 1s\n",
        "\
* real-valued XSPICE event trace oracle
a_src [din] src
a_d2r [din] r d2r
a_gain r rout rg
.model src d_source (input_file=\"stim.stim\")
.model d2r d_to_real (zero=-1 one=2 delay=100p)
.model rg real_gain (gain=3 out_offset=1 delay=50p)
.end
",
        1.3e-9,
        25.0e-12,
    );

    let r = real_event_values(&result, "r");
    assert!(
        r.iter()
            .any(|(time, value)| *time == 0.0 && (*value + 1.0).abs() <= 1.0e-12),
        "d_to_real should record initial real event at t=0, got {r:?}"
    );
    assert!(
        r.iter()
            .any(|(time, value)| (*time - 1.1e-9).abs() <= 1.0e-18
                && (*value - 2.0).abs() <= 1.0e-12),
        "d_to_real should record delayed high real event at 1.1ns, got {r:?}"
    );

    // ngspice-46 on this deck: `rout` holds `ic`, 0, from the operating
    // point, takes -2 at 100 ps, one delay after the call the operating point
    // queued at 50 ps, and 7 at 1.15 ns.
    assert_real_changes(
        &real_event_changes(&result, "rout"),
        &[(100.0e-12, -2.0), (1.15e-9, 7.0)],
    );
}

/// The changes of a real event net away from 0, the value it holds before
/// its first event: each value it took, with when, dropping a point that
/// repeats the value before it.
fn real_event_changes(result: &TransientResult, node: &str) -> Vec<(f64, f64)> {
    let mut changes: Vec<(f64, f64)> = Vec::new();
    for (time, value) in real_event_values(result, node) {
        if changes.last().map_or(0.0, |(_, last)| *last) != value {
            changes.push((time, value));
        }
    }
    changes
}

/// `actual` names the changes `expected` does, each within a femtosecond
/// rounding of its time.
fn assert_real_changes(actual: &[(f64, f64)], expected: &[(f64, f64)]) {
    assert!(
        actual.len() == expected.len()
            && actual.iter().zip(expected).all(|(got, want)| {
                (got.0 - want.0).abs() <= 1.0e-18 && (got.1 - want.1).abs() <= 1.0e-12
            }),
        "expected {expected:?}, got {actual:?}"
    );
}

/// `real_gain` holds `ic` through the operating point and queues its own call
/// one `delay` later, as ngspice-46's does (icm/xtraevt/real_gain/cfunc.mod,
/// `cm_event_queue(delay)`): that call posts the gain one `delay` after it,
/// so `r2` first moves at 6 ns. An input event ahead of the call posts one
/// `delay` after itself instead, and the call then changes nothing. ngspice-46
/// prints this deck's real nets as:
///
/// ```text
/// time        r1  r2     re1  re2
/// 0           -1   0     -1    0
/// 1.7675e-09  -1   0      3    0
/// 4.7675e-09  -1   0      3    7.25
/// 6e-09       -1  -0.75   3    7.25
/// 1.2025e-08   3  -0.75   3    7.25
/// 1.5025e-08   3   7.25   3    7.25
/// ```
#[test]
fn real_gain_first_posts_one_delay_after_the_call_its_operating_point_queued() {
    assert_real_gain_first_posts_after_its_queued_call("");
}

/// UIC skips the analog operating point, not the event side's: ngspice
/// solves it (`EVTop`, dctran.c) under MODEUIC too, so `real_gain` holds `ic`
/// and queues its call there all the same. ngspice-46 prints this deck with
/// `.tran 0.05n 40n uic` exactly as without the `uic`, the table above.
#[test]
fn real_gain_under_uic_first_posts_one_delay_after_its_queued_call() {
    assert_real_gain_first_posts_after_its_queued_call(".tran 0.05n 20n uic\n");
}

/// Run the two-chain `real_gain` deck, with `tran` before its `.end`, and
/// hold `r2` and `re2` to ngspice-46's first changes. Each converter dates
/// its edge at the timepoint that reads it, so `r1` and `re1` change wherever
/// this run's steps put them; `r2` and `re2` are compared one `delay` after
/// them.
fn assert_real_gain_first_posts_after_its_queued_call(tran: &str) {
    let netlist = Netlist::parse(&format!(
        "\
* real_gain's first output
vs s 0 pulse(0 1 10n 1n 1n 30n 80n)
ve e 0 pulse(0 1 0.2n 0.1n 0.1n 30n 80n)
aad [s e] [d de] adc1
.model adc1 adc_bridge(in_low=0.5 in_high=0.5 rise_delay=1n fall_delay=1n)
adr d NULL r1 d2r
adre de NULL re1 d2r
.model d2r d_to_real(zero=-1 one=3 delay=0.5n)
ag r1 r2 g1
age re1 re2 g1
.model g1 real_gain(in_offset=0.5 gain=2 out_offset=0.25 delay=3n ic=0)
arv2 r2 a2 rv1
arve re2 ae rv1
.model rv1 real_to_v(gain=1 transition_time=1n)
r4 a2 0 1k
r5 ae 0 1k
{tran}.end
"
    ))
    .expect("the deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 20e-9, 0.05e-9)
        .expect("transient solves");
    let r1 = real_event_changes(&result, "r1");
    let re1 = real_event_changes(&result, "re1");
    assert_eq!(r1.len(), 2, "{r1:?}");
    assert_eq!(re1.len(), 2, "{re1:?}");
    let delay = 3e-9;
    assert_real_changes(
        &real_event_changes(&result, "r2"),
        &[(6e-9, -0.75), (r1[1].0 + delay, 7.25)],
    );
    assert_real_changes(
        &real_event_changes(&result, "re2"),
        &[(re1[1].0 + delay, 7.25)],
    );
}

/// `real_to_v` as ngspice-46's (icm/xtraevt/real_to_v/cfunc.mod): ngspice
/// calls it at each input event and again at the end of every accepted step
/// but the first (`EVTcall_hybrids`), and each call starts a new
/// `transition_time` ramp to the input from the level reached. So a step `h`
/// closes `h / transition_time` of the gap left, and with `gain` scaling only
/// a ramp's change, `a2` reads `in * gain` until the second step has
/// restarted its ramp and settles at the input itself after it. ngspice-46
/// prints this deck as:
///
/// ```text
/// time       a1 (gain 1)  a2 (gain 2)
/// 0          -1           -2
/// 5e-13      -1           -2
/// 1e-12      -1           -2
/// 2e-12      -1           -1
/// 1.37e-08   -1           -1          r1 steps -1 -> 3 here
/// 1.39e-08   -0.2          0.6
/// 1.41e-08    0.44         1.08
/// 1.43e-08    0.952        1.464
/// 1.47e-08    1.68928      2.01696
/// 3.99e-08    3            3
/// ```
///
/// This run's steps are ngspice's up to the edge, so it prints those rows
/// alike. It lands a step on the event and starts again from a short one,
/// where ngspice steps on at 0.2 ns, so after it each point is held to
/// ngspice's law over this run's own steps.
#[test]
fn real_to_v_closes_its_gap_by_a_share_of_each_step_as_ngspice_46_does() {
    let netlist = Netlist::parse(
        "\
* real_to_v: the ramp under a 0.2 ns maximum step
vs s 0 pulse(0 1 10n 1n 1n 30n 80n)
aad [s] [d] adc1
.model adc1 adc_bridge(in_low=0.5 in_high=0.5 rise_delay=1n fall_delay=1n)
adr d NULL r1 d2r
.model d2r d_to_real(zero=-1 one=3 delay=2n)
arv1 r1 a1 rv1
.model rv1 real_to_v(gain=1 transition_time=1n)
arv2 r1 a2 rv2
.model rv2 real_to_v(gain=2 transition_time=1n)
r1 a1 0 1k
r2 a2 0 1k
.tran 0.05n 40n 0 0.2n
.end
",
    )
    .expect("the deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 40e-9, 0.2e-9)
        .expect("transient solves");
    let time = &result.time;
    let a1 = transient_node_series(&result, "a1");
    let a2 = transient_node_series(&result, "a2");
    let edge = 13.7e-9;
    assert_real_changes(
        &real_event_changes(&result, "r1"),
        &[(0.0, -1.0), (edge, 3.0)],
    );

    let rows = |at: f64| {
        let k = time
            .iter()
            .position(|t| (t - at).abs() <= 1e-18)
            .unwrap_or_else(|| panic!("no point at {at:e}: {time:?}"));
        (a1[k], a2[k])
    };
    for (at, want) in [
        (0.0, (-1.0, -2.0)),
        (0.5e-12, (-1.0, -2.0)),
        (1e-12, (-1.0, -2.0)),
        (2e-12, (-1.0, -1.0)),
        (edge, (-1.0, -1.0)),
    ] {
        assert_eq!(rows(at), want, "at {at:e}");
    }

    let (target, transition) = (3.0, 1e-9);
    let first = time.iter().position(|t| (t - edge).abs() <= 1e-18).unwrap();
    for k in first + 1..time.len() {
        let (from, h) = (a1[k - 1], time[k] - time[k - 1]);
        let share = if h < transition { h / transition } else { 1.0 };
        let level = from + (target - from) * share;
        let gained = if h < transition {
            from + (target - from) * share * 2.0
        } else {
            target * 2.0
        };
        assert!(
            (a1[k] - level).abs() <= 1e-9 && (a2[k] - gained).abs() <= 1e-9,
            "at {:e} after a {h:e} step from {from}: a1 {} (want {level}), a2 {} (want {gained})",
            time[k],
            a1[k],
            a2[k]
        );
    }
    let last = time.len() - 1;
    assert!(
        (a1[last] - 3.0).abs() <= 1e-9 && (a2[last] - 3.0).abs() <= 1e-9,
        "both settle at the input itself: a1 {} a2 {}",
        a1[last],
        a2[last]
    );
}

#[test]
fn control_esave_none_suppresses_digital_event_trace_output() {
    let result = run_temp_deck(
        "rspice-d-source-esave-none",
        "0 0s\n1n 1s\n2n Uu\n",
        "\
* d_source esave none trace policy
a_src [d] src
a_d2r [d] r d2r
.model src d_source (input_file=\"stim.stim\")
.model d2r d_to_real
.control
esave none
.endc
.end
",
        2.5e-9,
        100.0e-12,
    );

    assert!(
        result.digital_traces.is_empty(),
        "esave none should suppress digital event trace output, got {:?}",
        result.digital_traces
    );
    assert!(
        result.real_traces.is_empty(),
        "esave none should suppress real event trace output, got {:?}",
        result.real_traces
    );
}

/// `.save` selects analog outputs; only `esave` limits event nets (ngspice
/// `evtprint.c` `EVTsave`). A deck saving one voltage still records its event
/// nets, `esave none` records none, a list records exactly the nets it names,
/// in either spelling, and a name that is no event net is refused.
#[test]
fn esave_alone_limits_event_nets_and_save_does_not() {
    let deck = |cards: &str| {
        format!(
            "* esave selects event nets\n\
             a_src [d] src\n\
             a_inv d dn inv\n\
             a_dac [dn] [out] dac\n\
             .model src d_source (input_file=\"stim.stim\")\n\
             .model inv d_inverter\n\
             .model dac dac_bridge (out_low=0 out_high=1)\n\
             rload out 0 1k\n\
             .save v(out)\n\
             {cards}\n\
             .end\n"
        )
    };
    let event_nets = |result: &TransientResult| {
        let mut names: Vec<_> = result
            .digital_traces
            .iter()
            .map(|trace| trace.node_name.to_ascii_lowercase())
            .collect();
        names.sort();
        names
    };
    let run = |cards: &str| {
        run_temp_deck(
            "rspice-esave-selection",
            "0 0s\n1n 1s\n",
            &deck(cards),
            2.0e-9,
            100.0e-12,
        )
    };

    let saved = run("");
    assert_eq!(
        event_nets(&saved),
        ["d", "dn"],
        "a voltage save keeps event nets"
    );
    assert!(
        !transient_node_series(&saved, "out").is_empty(),
        "and the saved voltage"
    );
    assert!(event_nets(&run(".esave none")).is_empty());
    assert_eq!(event_nets(&run(".esave all")), ["d", "dn"]);
    assert_eq!(event_nets(&run(".esave dn")), ["dn"]);
    assert_eq!(event_nets(&run(".esave Dn")), ["dn"]);
    assert_eq!(event_nets(&run(".control\nesave d\n.endc")), ["d"]);

    let dir = unique_temp_dir("rspice-esave-unknown");
    fs::create_dir_all(&dir).expect("create esave fixture dir");
    fs::write(dir.join("stim.stim"), "0 0s\n1n 1s\n").expect("write stimulus");
    let deck_path = dir.join("deck.cir");
    fs::write(&deck_path, deck(".esave dn Out")).expect("write deck");
    let error = Engine::default()
        .run_tran(&parse_file(&deck_path), 2.0e-9, 100.0e-12)
        .expect_err("an analog node is not an event node");
    let _ = fs::remove_dir_all(dir);
    assert!(
        error.to_string().contains("'Out' is not an event node"),
        "the refusal quotes the deck's spelling: {error}"
    );
}

#[test]
fn d_buffer_inertial_unknown_third_value_uses_stable_previous_delay_like_ngspice() {
    let result = run_temp_deck(
        "rspice-d-buffer-inertial-unknown-third",
        "0 0s\n1n 1s\n1.2n Us\n",
        "\
* d_buffer inertial pending-transition unknown delay oracle
a_src [din] src
a_buf [din] [out] buf
.model src d_source (input_file=\"stim.stim\")
.model buf d_buffer (rise_delay=1n fall_delay=4n inertial_delay=true)
.end
",
        3.0e-9,
        50.0e-12,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 2.2e-9).abs() <= 1.0e-18 && token == "Us"),
        "unknown transition during pending low-to-high pulse should use the stable low value's rise delay like ngspice, got {trace:?}"
    );
}

#[test]
fn bidi_bridge_forced_adc_drives_digital_vector_from_analog_thresholds() {
    let netlist = Netlist::parse(
        "\
* bidi_bridge forced analog-to-digital direction
vin a 0 pwl(0 0 1n 0 1.01n 3.3)
ab a [d] null bd
.model bd bidi_bridge (direction=1 in_low=0.8 in_high=2.0 rise_delay=1p fall_delay=1p)
.end
",
    )
    .expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 2.0e-9, 50.0e-12)
        .expect("transient solves");

    let trace = digital_tokens(&result, "d");
    assert!(
        trace
            .iter()
            .any(|(time, token)| *time <= 2.0e-12 && token == "0s"),
        "forced ADC should emit a digital zero for the low analog input: {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| *time >= 1.0e-9 && token == "1s"),
        "forced ADC should emit a digital one after the analog input crosses in_high: {trace:?}"
    );
}

#[test]
fn bidi_bridge_strength_two_emits_high_z_strength_like_ngspice() {
    let netlist = Netlist::parse(
        "\
* bidi_bridge strength=2 high-z strength oracle
vin a 0 dc 3.3
ab [a] [d] null bd
.model bd bidi_bridge (direction=1 strength=2 in_low=0.8 in_high=2.0 rise_delay=1p fall_delay=1p)
.end
",
    )
    .expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 1.0e-9, 100.0e-12)
        .expect("transient solves");

    let trace = digital_tokens(&result, "d");
    assert!(
        trace
            .iter()
            .any(|(time, token)| *time <= 2.0e-12 && token == "1z"),
        "ngspice bidi_bridge passes strength=2 through as HI_IMPEDANCE, got {trace:?}"
    );
}

#[test]
fn bidi_bridge_forced_dac_drives_analog_vector_from_digital_input() {
    let result = run_temp_deck(
        "rspice-bidi-bridge-dac",
        "0 0s\n1n 1s\n2n 0s\n",
        "\
* bidi_bridge forced digital-to-analog direction
a_src [d] src
ab a [d] null bd
.model src d_source (input_file=\"stim.stim\")
.model bd bidi_bridge (direction=0 out_low=0 out_high=5 t_rise=1p t_fall=1p r_stl=1 r_sth=1 drive_low=10 drive_high=10)
rload a 0 1k
.end
",
        3.0e-9,
        50.0e-12,
    );
    let a = transient_node_series(&result, "a");

    let low_start = value_near_time(&result.time, a, 0.0);
    assert!(
        low_start.abs() < 0.05,
        "forced DAC should initially drive the analog node low, got {low_start}"
    );
    let high_window = max_between(&result.time, a, 1.1e-9, 1.9e-9);
    assert!(
        high_window > 4.9,
        "forced DAC should drive the analog node high after the digital one, max={high_window}"
    );
    let low_window = min_between(&result.time, a, 2.1e-9, 3.0e-9);
    assert!(
        low_window < 0.05,
        "forced DAC should return the analog node low after the digital zero, min={low_window}"
    );
}

#[test]
fn bidi_bridge_resistive_unknown_uses_asymmetric_open_circuit_target_like_ngspice() {
    let result = run_temp_deck(
        "rspice-bidi-bridge-ur-target",
        "0 Ur\n",
        "\
* bidi_bridge resistive unknown open-circuit target oracle
a_src [d] src
ab [a] [d] null bd
.model src d_source (input_file=\"stim.stim\")
.model bd bidi_bridge (direction=0 out_low=0 out_high=4 r_low=1000 r_high=3000 t_rise=1p t_fall=1p)
rload a 0 1000
.end
",
        1.0e-9,
        100.0e-12,
    );

    let a = transient_node_series(&result, "a");
    let settled = value_near_time(&result.time, a, 1.0e-9);
    assert!(
        (settled - 4.0 / 7.0).abs() <= 1.0e-6,
        "ngspice biases Ur toward r_low/(r_low+r_high), expected 4/7 V, got {settled:e}"
    );
}

#[test]
fn bidi_bridge_strong_unknown_biases_high_when_drive_high_exceeds_drive_low_like_ngspice() {
    let result = run_temp_deck(
        "rspice-bidi-bridge-us-target",
        "0 Us\n",
        "\
* bidi_bridge strong unknown open-circuit target oracle
a_src [d] src
ab [a] [d] null bd
.model src d_source (input_file=\"stim.stim\")
.model bd bidi_bridge (direction=0 out_low=0 out_high=4 drive_low=1 drive_high=10 r_stl=1000 r_sth=1000 t_rise=1p t_fall=1p)
rload a 0 1000
.end
",
        1.0e-9,
        100.0e-12,
    );

    let a = transient_node_series(&result, "a");
    let settled = value_near_time(&result.time, a, 1.0e-9);
    assert!(
        (settled - 8.0 / 3.0).abs() <= 1.0e-6,
        "ngspice biases strong unknown high when drive_high>drive_low, expected 8/3 V, got {settled:e}"
    );
}

#[test]
fn bidi_bridge_default_direction_passes_external_digital_drive_to_analog_side() {
    let result = run_temp_deck(
        "rspice-bidi-bridge-default-dac",
        "0 0s\n1n 1s\n",
        "\
* bidi_bridge default direction senses external digital drive
a_src [d] src
ab a [d] null bd
.model src d_source (input_file=\"stim.stim\")
.model bd bidi_bridge (out_low=0 out_high=3.3 t_rise=1p t_fall=1p r_stl=1 r_sth=1 drive_low=10 drive_high=10)
rload a 0 1k
.end
",
        2.0e-9,
        50.0e-12,
    );
    let a = transient_node_series(&result, "a");

    let high_window = max_between(&result.time, a, 1.1e-9, 2.0e-9);
    assert!(
        high_window > 3.2,
        "default bidirectional bridge should pass an external digital one to the analog side, max={high_window}"
    );
}

#[test]
fn digital_event_nodes_resolve_multiple_active_drivers_by_strength() {
    let netlist = Netlist::parse(
        "\
* XSPICE digital nodes must resolve simultaneous active drivers
aup [bus] pu
adn [bus] pd
.model pu d_pullup
.model pd d_pulldown
.end
",
    )
    .expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 1.0e-12, 1.0e-12)
        .expect("transient solves");

    let trace = digital_tokens(&result, "bus");
    assert!(
        trace
            .iter()
            .any(|(time, token)| *time == 0.0 && token == "Ur"),
        "equal resistive pullup and pulldown drivers must resolve to Ur, got {trace:?}"
    );
}

#[test]
fn open_output_models_clamp_delays_below_official_minimum_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();

    for (model_name, params) in [
        (
            "d_open_c",
            vec![
                ("open_delay".to_string(), 0.0),
                ("fall_delay".to_string(), -1.0e-9),
            ],
        ),
        (
            "d_open_e",
            vec![
                ("rise_delay".to_string(), 0.0),
                ("open_delay".to_string(), -1.0e-9),
            ],
        ),
    ] {
        let model = registry
            .running(model_name)
            .unwrap_or_else(|| panic!("{model_name} is registered"));
        XspiceInstance::new(
            format!("a_{model_name}_delay_clamp"),
            model,
            vec![PortConnection::Digital(1), PortConnection::Digital(2)],
            &params,
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("{model_name} below-limit delays should clamp like ngspice, got {err}")
        });
    }
}

#[test]
fn open_output_models_use_clamped_delay_minimum_in_transient() {
    let result = run_temp_deck(
        "rspice-open-output-delay-clamp",
        "0 0s\n1n 1s\n2n 0s\n",
        "\
* d_open_c and d_open_e delay lower-bound clamp oracle
a_src [din] src
a_oc [din] [outc] oc
a_oe [din] [oute] oe
.model src d_source (input_file=\"stim.stim\")
.model oc d_open_c (open_delay=0 fall_delay=-1n)
.model oe d_open_e (rise_delay=0 open_delay=-1n)
.end
",
        2.2e-9,
        50.0e-12,
    );

    let outc = digital_tokens(&result, "outc");
    assert!(
        outc.iter()
            .any(|(time, token)| *time == 0.0 && token == "0s"),
        "d_open_c drives its first level at the operating point like ngspice, got {outc:?}"
    );
    assert!(
        outc.iter()
            .any(|(time, token)| (*time - 1.001e-9).abs() <= 1.0e-18 && token == "1z"),
        "d_open_c open_delay should clamp to 1ps like ngspice, got {outc:?}"
    );

    let oute = digital_tokens(&result, "oute");
    assert!(
        oute.iter()
            .any(|(time, token)| *time == 0.0 && token == "0z"),
        "d_open_e drives its first level at the operating point like ngspice, got {oute:?}"
    );
    assert!(
        oute.iter()
            .any(|(time, token)| (*time - 1.001e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_open_e rise_delay should clamp to 1ps like ngspice, got {oute:?}"
    );
}

#[test]
fn d_open_c_outputs_high_z_for_logic_one_like_ngspice() {
    let result = run_temp_deck(
        "rspice-d-open-c",
        "0 0s\n1n 1s\n2n Uu\n",
        "\
* d_open_c official strength semantics
a_src [din] src
a_open [din] [out] oc
.model src d_source (input_file=\"stim.stim\")
.model oc d_open_c (fall_delay=1p open_delay=1p)
.end
",
        2.2e-9,
        0.1e-9,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| *time == 0.0 && token == "0s"),
        "d_open_c input zero must drive a strong zero from the operating point: {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.001e-9).abs() <= 1.0e-18 && token == "1z"),
        "d_open_c input one must emit logic-one high-Z after open_delay: {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 2.001e-9).abs() <= 1.0e-18 && token == "Uu"),
        "d_open_c unknown input must emit undetermined unknown: {trace:?}"
    );
}

#[test]
fn d_open_e_outputs_high_z_for_logic_zero_like_ngspice() {
    let result = run_temp_deck(
        "rspice-d-open-e",
        "0 0s\n1n 1s\n2n Uu\n",
        "\
* d_open_e official strength semantics
a_src [din] src
a_open [din] [out] oe
.model src d_source (input_file=\"stim.stim\")
.model oe d_open_e (open_delay=1p rise_delay=1p)
.end
",
        2.2e-9,
        0.1e-9,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| *time == 0.0 && token == "0z"),
        "d_open_e input zero must emit logic-zero high-Z from the operating point: {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.001e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_open_e input one must drive a strong one after rise_delay: {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 2.001e-9).abs() <= 1.0e-18 && token == "Uu"),
        "d_open_e unknown input must emit undetermined unknown: {trace:?}"
    );
}

#[test]
fn open_output_inertial_unknown_third_value_uses_stable_previous_delay_like_ngspice() {
    let result = run_temp_deck(
        "rspice-open-output-inertial-unknown-third",
        "0 0s\n5n 1s\n5.2n Us\n",
        "\
* d_open_c/d_open_e inertial pending-transition unknown delay oracle
a_src [din] src
a_oc [din] [outc] oc
a_oe [din] [oute] oe
.model src d_source (input_file=\"stim.stim\")
.model oc d_open_c (open_delay=1n fall_delay=4n inertial_delay=true)
.model oe d_open_e (rise_delay=1n open_delay=4n inertial_delay=true)
.end
",
        7.0e-9,
        50.0e-12,
    );

    let outc = digital_tokens(&result, "outc");
    assert!(
        outc.iter()
            .any(|(time, token)| (*time - 6.2e-9).abs() <= 1.0e-18 && token == "Uu"),
        "d_open_c unknown transition during pending low-to-open pulse should use stable low open_delay like ngspice, got {outc:?}"
    );

    let oute = digital_tokens(&result, "oute");
    assert!(
        oute.iter()
            .any(|(time, token)| (*time - 6.2e-9).abs() <= 1.0e-18 && token == "Uu"),
        "d_open_e unknown transition during pending low-to-high pulse should use stable low rise_delay like ngspice, got {oute:?}"
    );
}

#[test]
fn d_buffer_transport_delay_preserves_short_pulse() {
    let result = run_temp_deck(
        "rspice-d-buffer-transport-delay",
        "0 0s\n1n 1s\n1.4n 0s\n3n 1s\n",
        "\
* transport delay keeps a pulse shorter than the propagation delay
a_src [din] src
a_buf [din] [out] buf
.model src d_source (input_file=\"stim.stim\")
.model buf d_buffer (rise_delay=1n fall_delay=1n inertial_delay=false)
.end
",
        4.2e-9,
        0.1e-9,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 2.0e-9).abs() <= 1.0e-18 && token == "1s"),
        "transport delay must preserve the delayed high pulse, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 2.4e-9).abs() <= 1.0e-18 && token == "0s"),
        "transport delay must preserve the delayed return low, got {trace:?}"
    );
}

#[test]
fn d_buffer_inertial_delay_swallows_short_pulse() {
    let result = run_temp_deck(
        "rspice-d-buffer-inertial-delay",
        "0 0s\n1n 1s\n1.4n 0s\n3n 1s\n",
        "\
* inertial delay swallows a pulse shorter than the propagation delay
a_src [din] src
a_buf [din] [out] buf
.model src d_source (input_file=\"stim.stim\")
.model buf d_buffer (rise_delay=1n fall_delay=1n inertial_delay=true)
.end
",
        4.2e-9,
        0.1e-9,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        !trace
            .iter()
            .any(|(time, token)| *time < 3.5e-9 && token == "1s"),
        "inertial delay must swallow the 1ns..1.4ns input pulse, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 4.0e-9).abs() <= 1.0e-18 && token == "1s"),
        "inertial delay must still propagate a stable later transition, got {trace:?}"
    );
}

#[test]
fn d_tristate_clamps_delay_below_official_minimum_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();
    let model = registry
        .running("d_tristate")
        .expect("d_tristate is registered");

    for value in [0.0, -1.0e-9] {
        XspiceInstance::new(
            format!("a_tristate_delay_clamp_{value:e}"),
            model.clone(),
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
            ],
            &[("delay".to_string(), value)],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("d_tristate delay={value:e} should clamp like ngspice, got {err}")
        });
    }
}

#[test]
fn d_tristate_uses_clamped_delay_minimum_in_transient() {
    let result = run_temp_deck(
        "rspice-d-tristate-delay-clamp",
        "0 1s 1s\n1n 0s 1s\n",
        "\
* d_tristate delay lower-bound clamp oracle
a_src [din en] src
a_tri [din] [en] [out] tri
.model src d_source (input_file=\"stim.stim\")
.model tri d_tristate (delay=0)
.end
",
        1.2e-9,
        50.0e-12,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| *time == 0.0 && token == "1s"),
        "d_tristate drives its operating-point output at t=0 like ngspice-46, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.001e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_tristate transition should clamp zero delay to 1ps like ngspice, got {trace:?}"
    );
}

#[test]
fn d_tristate_uses_official_delay_parameter() {
    let result = run_temp_deck(
        "rspice-d-tristate-delay",
        "0 1s 1s\n0.5n 0s 1s\n",
        "\
* d_tristate has a single official delay parameter
a_src [din en] src
a_tri [din] [en] [out] tri
.model src d_source (input_file=\"stim.stim\")
.model tri d_tristate (delay=250p)
.end
",
        1.2e-9,
        50.0e-12,
    );

    // ngspice-46 prints 1s at 0 and 0s at 0.75 ns.
    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 0.75e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_tristate must use delay=250p for the falling input, got {trace:?}"
    );
    assert!(
        !trace
            .iter()
            .any(|(time, token)| (*time - 1.0e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_tristate must not fall back to rise_delay default when delay is set, got {trace:?}"
    );
}

#[test]
fn d_tristate_disabled_output_preserves_input_state_high_z() {
    let result = run_temp_deck(
        "rspice-d-tristate-highz-state",
        "0 1s 0s\n1n 0s 0s\n",
        "\
* disabled d_tristate preserves the input state and emits high-Z strength
a_src [din en] src
a_tri [din] [en] [out] tri
.model src d_source (input_file=\"stim.stim\")
.model tri d_tristate (delay=1p)
.end
",
        1.2e-9,
        0.1e-9,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| *time == 0.0 && token == "1z"),
        "disabled d_tristate with high input must emit 1z at the operating point, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.001e-9).abs() <= 1.0e-18 && token == "0z"),
        "disabled d_tristate with low input must emit 0z after delay, got {trace:?}"
    );
}

#[test]
fn d_tristate_inertial_keeps_independent_state_and_strength_transitions() {
    let result = run_temp_deck(
        "rspice-d-tristate-inertial-two-channel",
        "0 0s 0s\n1n 1s 0s\n1.2n 1s 1s\n",
        "\
* official d_tristate inertial delay tracks state and strength channels separately
a_src [din en] src
a_tri [din] [en] [out] tri
.model src d_source (input_file=\"stim.stim\")
.model tri d_tristate (delay=1n inertial_delay=true)
.end
",
        2.5e-9,
        0.1e-9,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 2.0e-9).abs() <= 1.0e-18 && token == "1z"),
        "d_tristate must preserve the pending state transition at 2ns, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 2.2e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_tristate must apply the later strength transition at 2.2ns, got {trace:?}"
    );
}

#[test]
fn d_lut_uses_official_table_string_order_and_delays() {
    let result = run_temp_deck(
        "rspice-d-lut-table-delays",
        "0 0s 0s\n1n 1s 0s\n2n 1s 1s\n",
        "\
* d_lut uses low-order input bits and separate rise/fall delays
a_src [a b] src
a_lut [a b] [out] lut
.model src d_source (input_file=\"stim.stim\")
.model lut d_lut (table_values=\"0110\" rise_delay=100p fall_delay=200p)
.end
",
        2.5e-9,
        50.0e-12,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.1e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_lut input vector 10 should index table[1] and rise after rise_delay, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 2.2e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_lut input vector 11 should index table[3] and fall after fall_delay, got {trace:?}"
    );
}

#[test]
fn d_genlut_uses_concatenated_tables_and_per_output_delays() {
    let result = run_temp_deck(
        "rspice-d-genlut-table-delays",
        "0 0s 0s\n1n 1s 0s\n2n 1s 1s\n",
        "\
* d_genlut concatenates one truth table per output bit
a_src [a b] src
a_lut [a b] [sum carry] lut
.model src d_source (input_file=\"stim.stim\")
.model lut d_genlut (table_values=\"01100001\" rise_delay=[100p 400p] fall_delay=[200p 300p])
.end
",
        2.7e-9,
        50.0e-12,
    );

    let sum = digital_tokens(&result, "sum");
    let carry = digital_tokens(&result, "carry");
    assert!(
        sum.iter()
            .any(|(time, token)| (*time - 1.1e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_genlut output[0] should use table[1] and rise_delay[0], got {sum:?}"
    );
    assert!(
        sum.iter()
            .any(|(time, token)| (*time - 2.2e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_genlut output[0] should fall with fall_delay[0], got {sum:?}"
    );
    assert!(
        carry
            .iter()
            .any(|(time, token)| (*time - 2.4e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_genlut output[1] should use the second concatenated table and rise_delay[1], got {carry:?}"
    );
    assert!(
        !carry
            .iter()
            .any(|(time, token)| (*time - 2.2e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_genlut output[1] must not reuse output[0]'s fall delay, got {carry:?}"
    );
}

#[test]
fn d_fdiv_clamps_delays_below_official_minimum_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();
    let model = registry.running("d_fdiv").expect("d_fdiv is registered");

    XspiceInstance::new(
        "a_fdiv_delay_clamp".to_string(),
        model,
        vec![PortConnection::Digital(1), PortConnection::Digital(2)],
        &[
            ("rise_delay".to_string(), 0.0),
            ("fall_delay".to_string(), -1.0e-9),
        ],
        &[],
        &[],
        &[],
    )
    .unwrap_or_else(|err| panic!("d_fdiv below-limit delays should clamp like ngspice, got {err}"));
}

#[test]
fn d_fdiv_accepts_and_clamps_counter_params_below_official_minimum_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();
    let model = registry.running("d_fdiv").expect("d_fdiv is registered");

    for (param_name, value) in [
        ("div_factor", 0.0),
        ("high_cycles", -1.0),
        ("i_count", -2.0),
    ] {
        XspiceInstance::new(
            format!("a_fdiv_{param_name}_clamp"),
            model.clone(),
            vec![PortConnection::Digital(1), PortConnection::Digital(2)],
            &[(param_name.to_string(), value)],
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("d_fdiv {param_name}={value:e} should clamp like ngspice, got {err}")
        });
    }
}

#[test]
fn d_fdiv_uses_clamped_delay_minimum_in_transient() {
    let result = run_temp_deck(
        "rspice-d-fdiv-delay-clamp",
        "0 0s\n1n 1s\n1.5n 0s\n2n 1s\n2.5n 0s\n3n 1s\n",
        "\
* d_fdiv delay lower-bound clamp oracle
a_src [clk] src
a_div [clk] [out] div
.model src d_source (input_file=\"stim.stim\")
.model div d_fdiv (div_factor=2 high_cycles=1 rise_delay=0 fall_delay=-1n)
.end
",
        3.4e-9,
        50.0e-12,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.001e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_fdiv rise_delay should clamp to 1ps like ngspice, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 2.001e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_fdiv fall_delay should clamp to 1ps like ngspice, got {trace:?}"
    );
}

#[test]
fn d_fdiv_counts_rising_edges_and_uses_high_cycle_window() {
    let result = run_temp_deck(
        "rspice-d-fdiv-divide-window",
        "0 0s\n1n 1s\n1.2n 0s\n2n 1s\n2.2n 0s\n3n 1s\n3.2n 0s\n4n 1s\n4.2n 0s\n5n 1s\n",
        "\
* d_fdiv divides rising input edges and keeps output high for high_cycles counts
a_src [clk] src
a_div [clk] [out] div
.model src d_source (input_file=\"stim.stim\")
.model div d_fdiv (div_factor=4 high_cycles=2 rise_delay=100p fall_delay=200p)
.end
",
        5.4e-9,
        50.0e-12,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.1e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_fdiv first rising edge should raise output after rise_delay, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 3.2e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_fdiv high_cycles=2 should drop output on the third rising edge after fall_delay, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 5.1e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_fdiv div_factor=4 should restart the high window on the fifth rising edge, got {trace:?}"
    );
}

#[test]
fn d_state_accepts_official_nullable_input_and_reset_ports() {
    let dir = unique_temp_dir("rspice-d-state-null-ports");
    fs::create_dir_all(&dir).expect("create d_state fixture dir");
    fs::write(dir.join("clk.stim"), "0 0s\n1n 1s\n").expect("write d_state clock");
    fs::write(dir.join("state.tbl"), "0 1s -> 0\n").expect("write d_state table");
    let deck_path = dir.join("deck.cir");

    fs::write(
        &deck_path,
        "\
* d_state official nullable input vector and reset
a_clk [clk] src
a_state null clk null [out] sm
.model src d_source (input_file=\"clk.stim\")
.model sm d_state (state_file=\"state.tbl\" reset_state=0 clk_delay=1p reset_delay=1p)
.end
",
    )
    .expect("write d_state deck");

    let netlist = parse_file(&deck_path);
    let result = Engine::default()
        .run_tran(&netlist, 1.5e-9, 50.0e-12)
        .expect("transient solves");
    let _ = fs::remove_dir_all(dir);

    let out = digital_tokens(&result, "out");
    assert!(
        out.iter()
            .any(|(time, token)| *time == 0.0 && token == "1s"),
        "d_state with null input and null reset should initialize from reset_state output, got {out:?}"
    );
}

#[test]
fn d_state_ignores_arrow_position_token_like_ngspice() {
    let dir = unique_temp_dir("rspice-d-state-arrow-token");
    fs::create_dir_all(&dir).expect("create d_state fixture dir");
    fs::write(dir.join("clk.stim"), "0 0s\n1n 1s\n").expect("write d_state clock");
    fs::write(dir.join("state.tbl"), "0 1s bogus 0\n").expect("write d_state table");
    let deck_path = dir.join("deck.cir");

    fs::write(
        &deck_path,
        "\
* d_state arrow-position token oracle
a_clk [clk] src
a_state null clk null [out] sm
.model src d_source (input_file=\"clk.stim\")
.model sm d_state (state_file=\"state.tbl\" reset_state=0 clk_delay=1p reset_delay=1p)
.end
",
    )
    .expect("write d_state deck");

    let netlist = parse_file(&deck_path);
    let result = Engine::default()
        .run_tran(&netlist, 1.5e-9, 50.0e-12)
        .expect("transient solves");
    let _ = fs::remove_dir_all(dir);

    let out = digital_tokens(&result, "out");
    assert!(
        out.iter()
            .any(|(time, token)| *time == 0.0 && token == "1s"),
        "ngspice ignores the d_state arrow-position token and initializes high, got {out:?}"
    );
}

#[test]
fn d_state_accepts_cnvgettok_separators_like_ngspice() {
    let dir = unique_temp_dir("rspice-d-state-cnv-separators");
    fs::create_dir_all(&dir).expect("create d_state fixture dir");
    fs::write(dir.join("clk.stim"), "0 0s\n1n 1s\n").expect("write d_state clock");
    fs::write(dir.join("state.tbl"), "(0),(1s),bogus,(0)\n").expect("write d_state table");
    let deck_path = dir.join("deck.cir");

    fs::write(
        &deck_path,
        "\
* d_state CNVgettok separator oracle
a_clk [clk] src
a_state null clk null [out] sm
.model src d_source (input_file=\"clk.stim\")
.model sm d_state (state_file=\"state.tbl\" reset_state=0 clk_delay=1p reset_delay=1p)
.end
",
    )
    .expect("write d_state deck");

    let netlist = parse_file(&deck_path);
    let result = Engine::default()
        .run_tran(&netlist, 1.5e-9, 50.0e-12)
        .expect("transient solves");
    let _ = fs::remove_dir_all(dir);

    let out = digital_tokens(&result, "out");
    assert!(
        out.iter()
            .any(|(time, token)| *time == 0.0 && token == "1s"),
        "ngspice d_state tokenizes '=(), ' separators in state files, got {out:?}"
    );
}

#[test]
fn d_state_indented_star_rows_return_without_fatal_error_like_ngspice() {
    let dir = unique_temp_dir("rspice-d-state-indented-star");
    fs::create_dir_all(&dir).expect("create d_state fixture dir");
    fs::write(dir.join("clk.stim"), "0 0s\n1n 1s\n").expect("write d_state clock");
    fs::write(dir.join("state.tbl"), " * indented comment\n0 1s -> 0\n")
        .expect("write d_state table");
    let deck_path = dir.join("deck.cir");

    fs::write(
        &deck_path,
        "\
* d_state column-zero comment oracle
a_clk [clk] src
a_state null clk null [out] sm
.model src d_source (input_file=\"clk.stim\")
.model sm d_state (state_file=\"state.tbl\" reset_state=0 clk_delay=1p reset_delay=1p)
.end
",
    )
    .expect("write d_state deck");

    let netlist = parse_file(&deck_path);
    Engine::default()
        .run_tran(&netlist, 1.5e-9, 50.0e-12)
        .expect("ngspice logs malformed d_state rows and returns without fatal error");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn d_state_missing_reset_state_returns_without_fatal_error_like_ngspice() {
    let dir = unique_temp_dir("rspice-d-state-missing-reset");
    fs::create_dir_all(&dir).expect("create d_state fixture dir");
    fs::write(dir.join("clk.stim"), "0 0s\n1n 1s\n").expect("write d_state clock");
    fs::write(dir.join("state.tbl"), "0 1s -> 0\n").expect("write d_state table");
    let deck_path = dir.join("deck.cir");

    fs::write(
        &deck_path,
        "\
* d_state missing reset_state index oracle
a_clk [clk] src
a_state null clk null [out] sm
.model src d_source (input_file=\"clk.stim\")
.model sm d_state (state_file=\"state.tbl\" reset_state=1 clk_delay=1p reset_delay=1p)
.end
",
    )
    .expect("write d_state deck");

    let netlist = parse_file(&deck_path);
    let result = Engine::default()
        .run_tran(&netlist, 0.2e-9, 50.0e-12)
        .expect("ngspice logs d_state index errors and returns without fatal error");
    let _ = fs::remove_dir_all(dir);

    let out = digital_tokens(&result, "out");
    assert_eq!(
        out,
        vec![(0.0, "1s".to_string())],
        "ngspice leaves d_state indices at row zero when reset_state is missing, got {out:?}"
    );
}

#[test]
fn d_state_missing_transition_target_returns_without_fatal_error_like_ngspice() {
    let dir = unique_temp_dir("rspice-d-state-missing-transition");
    fs::create_dir_all(&dir).expect("create d_state fixture dir");
    fs::write(dir.join("in.stim"), "0 1s\n").expect("write d_state input");
    fs::write(dir.join("clk.stim"), "0 0s\n1n 1s\n").expect("write d_state clock");
    fs::write(dir.join("state.tbl"), "0 1s 1 -> 1\n").expect("write d_state table");
    let deck_path = dir.join("deck.cir");

    fs::write(
        &deck_path,
        "\
* d_state missing transition target oracle
a_in [din] insrc
a_clk [clk] clksrc
a_state [din] clk null [out] sm
.model insrc d_source (input_file=\"in.stim\")
.model clksrc d_source (input_file=\"clk.stim\")
.model sm d_state (state_file=\"state.tbl\" reset_state=0 clk_delay=1p reset_delay=1p)
.end
",
    )
    .expect("write d_state deck");

    let netlist = parse_file(&deck_path);
    let result = Engine::default()
        .run_tran(&netlist, 1.5e-9, 50.0e-12)
        .expect("ngspice logs d_state transition index errors and returns without fatal error");
    let _ = fs::remove_dir_all(dir);

    let out = digital_tokens(&result, "out");
    assert_eq!(
        out,
        vec![(0.0, "1s".to_string())],
        "missing d_state transition targets should leave the previous output event unchanged, got {out:?}"
    );
}

#[test]
fn d_state_applies_suffix_after_exponent_in_state_ids_like_ngspice() {
    let dir = unique_temp_dir("rspice-d-state-exponent-suffix");
    fs::create_dir_all(&dir).expect("create d_state fixture dir");
    fs::write(dir.join("clk.stim"), "0 0s\n1n 1s\n").expect("write d_state clock");
    fs::write(dir.join("state.tbl"), "1e3k 1s -> 1e3k\n").expect("write d_state table");
    let deck_path = dir.join("deck.cir");

    fs::write(
        &deck_path,
        "\
* d_state state id numeric conversion oracle
a_clk [clk] src
a_state null clk null [out] sm
.model src d_source (input_file=\"clk.stim\")
.model sm d_state (state_file=\"state.tbl\" reset_state=1000000 clk_delay=1p reset_delay=1p)
.end
",
    )
    .expect("write d_state deck");

    let netlist = parse_file(&deck_path);
    let result = Engine::default()
        .run_tran(&netlist, 0.2e-9, 50.0e-12)
        .expect("transient solves");
    let _ = fs::remove_dir_all(dir);

    let out = digital_tokens(&result, "out");
    assert!(
        out.iter()
            .any(|(time, token)| *time == 0.0 && token == "1s"),
        "ngspice converts d_state id 1e3k to reset_state 1000000, got {out:?}"
    );
}

#[test]
fn d_state_accepts_unbounded_negative_delay_and_load_parameters_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();
    let d_state = registry.running("d_state").expect("d_state is registered");

    XspiceInstance::new(
        "a_d_state_negative_unbounded_params",
        d_state,
        vec![
            PortConnection::DigitalVector(vec![1]),
            PortConnection::Digital(2),
            PortConnection::Digital(3),
            PortConnection::DigitalVector(vec![4]),
        ],
        &[
            ("clk_delay".to_string(), -1.0e-9),
            ("reset_delay".to_string(), -1.0e-9),
            ("input_load".to_string(), -1.0e-12),
            ("clk_load".to_string(), -1.0e-12),
            ("reset_load".to_string(), -1.0e-12),
        ],
        &[],
        &[],
        &[],
    )
    .expect("ngspice accepts negative d_state delay/load parameters at construction");
}

#[test]
fn latches_clamp_delays_below_official_minimum_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();

    for (model_name, ports, params) in [
        (
            "d_dlatch",
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
                PortConnection::Digital(4),
                PortConnection::Digital(5),
                PortConnection::Digital(6),
            ],
            vec![
                ("data_delay".to_string(), 0.0),
                ("enable_delay".to_string(), -1.0e-9),
                ("set_delay".to_string(), 0.0),
                ("reset_delay".to_string(), -1.0e-9),
                ("rise_delay".to_string(), 0.0),
                ("fall_delay".to_string(), -1.0e-9),
            ],
        ),
        (
            "d_srlatch",
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
                PortConnection::Digital(4),
                PortConnection::Digital(5),
                PortConnection::Digital(6),
                PortConnection::Digital(7),
            ],
            vec![
                ("sr_delay".to_string(), 0.0),
                ("enable_delay".to_string(), -1.0e-9),
                ("set_delay".to_string(), 0.0),
                ("reset_delay".to_string(), -1.0e-9),
                ("rise_delay".to_string(), 0.0),
                ("fall_delay".to_string(), -1.0e-9),
            ],
        ),
    ] {
        let model = registry
            .running(model_name)
            .unwrap_or_else(|| panic!("{model_name} is registered"));
        XspiceInstance::new(
            format!("a_{model_name}_delay_clamp"),
            model,
            ports,
            &params,
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("{model_name} below-limit delays should clamp like ngspice, got {err}")
        });
    }
}

#[test]
fn latches_use_clamped_delay_minimum_in_transient() {
    let result = run_temp_deck(
        "rspice-latch-delay-clamp",
        "0 1s 0s 0s 0s 1s 0s\n1n 1s 1s 0s 0s 1s 0s\n1.5n 0s 1s 0s 0s 0s 1s\n",
        "\
* latch delay lower-bound clamp oracle
a_src [data enable set reset s r] src
a_dl [data] [enable] [set] [reset] [outd] [noutd] dl
a_sr [s] [r] [enable] [set] [reset] [outs] [nouts] sr
.model src d_source (input_file=\"stim.stim\")
.model dl d_dlatch (ic=0 data_delay=0 enable_delay=-1n set_delay=0 reset_delay=-1n rise_delay=0 fall_delay=-1n)
.model sr d_srlatch (ic=0 sr_delay=0 enable_delay=-1n set_delay=0 reset_delay=-1n rise_delay=0 fall_delay=-1n)
.end
",
        2.0e-9,
        50.0e-12,
    );

    let outd = digital_tokens(&result, "outd");
    assert!(
        outd.iter()
            .any(|(time, token)| (*time - 1.002e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_dlatch enable rise should use clamped enable_delay + clamped rise_delay, got {outd:?}"
    );
    assert!(
        outd.iter()
            .any(|(time, token)| (*time - 1.502e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_dlatch data fall should use clamped data_delay + clamped fall_delay, got {outd:?}"
    );

    let outs = digital_tokens(&result, "outs");
    assert!(
        outs.iter()
            .any(|(time, token)| (*time - 1.002e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_srlatch enable set should use clamped enable_delay + clamped rise_delay, got {outs:?}"
    );
    assert!(
        outs.iter()
            .any(|(time, token)| (*time - 1.502e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_srlatch SR reset should use clamped sr_delay + clamped fall_delay, got {outs:?}"
    );
}

#[test]
fn d_dlatch_accepts_official_async_ports_and_combines_input_and_output_delays() {
    let result = run_temp_deck(
        "rspice-d-dlatch-official-delays",
        "0 0s 0s 0s 0s\n\
         1n 1s 1s 0s 0s\n\
         2n 0s 1s 0s 0s\n\
         3n 0s 1s 1s 0s\n\
         3.5n 1s 1s 0s 0s\n\
         4n 1s 1s 0s 1s\n",
        "\
* d_dlatch official six-port interface and delay composition
a_src [data enable set reset] src
a_latch data enable set reset out nout latch
.model src d_source (input_file=\"stim.stim\")
.model latch d_dlatch (ic=0 enable_delay=200p data_delay=300p set_delay=100p reset_delay=400p rise_delay=10p fall_delay=20p)
.end
",
        4.8e-9,
        50.0e-12,
    );

    let out = digital_tokens(&result, "out");
    let nout = digital_tokens(&result, "nout");
    assert!(
        out.iter()
            .any(|(time, token)| *time == 0.0 && token == "0s"),
        "d_dlatch ic=0 should initialize out low at t=0, got {out:?}"
    );
    assert!(
        nout.iter()
            .any(|(time, token)| *time == 0.0 && token == "1s"),
        "d_dlatch ic=0 should initialize nout high at t=0, got {nout:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 1.210e-9).abs() <= 1.0e-18 && token == "1s"),
        "enable transition should drive out high after enable_delay + rise_delay, got {out:?}"
    );
    assert!(
        nout.iter()
            .any(|(time, token)| (*time - 1.220e-9).abs() <= 1.0e-18 && token == "0s"),
        "enable transition should drive nout low after enable_delay + fall_delay, got {nout:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 2.320e-9).abs() <= 1.0e-18 && token == "0s"),
        "data transition should drive out low after data_delay + fall_delay, got {out:?}"
    );
    assert!(
        nout.iter()
            .any(|(time, token)| (*time - 2.310e-9).abs() <= 1.0e-18 && token == "1s"),
        "data transition should drive nout high after data_delay + rise_delay, got {nout:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 3.110e-9).abs() <= 1.0e-18 && token == "1s"),
        "async set should drive out high after set_delay + rise_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 4.420e-9).abs() <= 1.0e-18 && token == "0s"),
        "async reset should drive out low after reset_delay + fall_delay, got {out:?}"
    );
}

#[test]
fn sequential_models_accept_and_clamp_ic_outside_official_range_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();

    for (model_name, ports) in [
        (
            "d_dff",
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
                PortConnection::Digital(4),
                PortConnection::Digital(5),
                PortConnection::Digital(6),
            ],
        ),
        (
            "d_tff",
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
                PortConnection::Digital(4),
                PortConnection::Digital(5),
                PortConnection::Digital(6),
            ],
        ),
        (
            "d_jkff",
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
                PortConnection::Digital(4),
                PortConnection::Digital(5),
                PortConnection::Digital(6),
                PortConnection::Digital(7),
            ],
        ),
        (
            "d_srff",
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
                PortConnection::Digital(4),
                PortConnection::Digital(5),
                PortConnection::Digital(6),
                PortConnection::Digital(7),
            ],
        ),
        (
            "d_dlatch",
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
                PortConnection::Digital(4),
                PortConnection::Digital(5),
                PortConnection::Digital(6),
            ],
        ),
        (
            "d_srlatch",
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
                PortConnection::Digital(4),
                PortConnection::Digital(5),
                PortConnection::Digital(6),
                PortConnection::Digital(7),
            ],
        ),
    ] {
        let model = registry
            .running(model_name)
            .unwrap_or_else(|| panic!("{model_name} is registered"));

        for ic in [-1.0, 3.0] {
            XspiceInstance::new(
                format!("a_{model_name}_ic_{ic:e}"),
                model.clone(),
                ports.clone(),
                &[("ic".to_string(), ic)],
                &[],
                &[],
                &[],
            )
            .unwrap_or_else(|err| {
                panic!("{model_name} ic={ic:e} should clamp like ngspice, got {err}")
            });
        }
    }
}

#[test]
fn edge_flipflops_clamp_delays_below_official_minimum_like_ngspice() {
    let registry = CodeModelRegistry::with_builtins();
    let params = [
        ("clk_delay".to_string(), 0.0),
        ("set_delay".to_string(), -1.0e-9),
        ("reset_delay".to_string(), 0.0),
        ("rise_delay".to_string(), 0.0),
        ("fall_delay".to_string(), -1.0e-9),
    ];

    for (model_name, ports) in [
        (
            "d_dff",
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
                PortConnection::Digital(4),
                PortConnection::Digital(5),
                PortConnection::Digital(6),
            ],
        ),
        (
            "d_tff",
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
                PortConnection::Digital(4),
                PortConnection::Digital(5),
                PortConnection::Digital(6),
            ],
        ),
        (
            "d_jkff",
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
                PortConnection::Digital(4),
                PortConnection::Digital(5),
                PortConnection::Digital(6),
                PortConnection::Digital(7),
            ],
        ),
        (
            "d_srff",
            vec![
                PortConnection::Digital(1),
                PortConnection::Digital(2),
                PortConnection::Digital(3),
                PortConnection::Digital(4),
                PortConnection::Digital(5),
                PortConnection::Digital(6),
                PortConnection::Digital(7),
            ],
        ),
    ] {
        let model = registry
            .running(model_name)
            .unwrap_or_else(|| panic!("{model_name} is registered"));
        XspiceInstance::new(
            format!("a_{model_name}_delay_clamp"),
            model,
            ports,
            &params,
            &[],
            &[],
            &[],
        )
        .unwrap_or_else(|err| {
            panic!("{model_name} below-limit delays should clamp like ngspice, got {err}")
        });
    }
}

#[test]
fn d_dff_uses_clamped_delay_minimum_in_transient() {
    let result = run_temp_deck(
        "rspice-d-dff-delay-clamp",
        "0 1s 0s 0s 0s\n1n 1s 1s 0s 0s\n1.5n 0s 0s 0s 0s\n2n 0s 1s 0s 0s\n",
        "\
* d_dff delay lower-bound clamp oracle
a_src [data clk set reset] src
a_ff [data] [clk] [set] [reset] [out] [nout] ff
.model src d_source (input_file=\"stim.stim\")
.model ff d_dff (ic=0 clk_delay=0 set_delay=-1n reset_delay=0 rise_delay=0 fall_delay=-1n)
.end
",
        2.4e-9,
        50.0e-12,
    );

    let out = digital_tokens(&result, "out");
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 1.002e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_dff output rise should use clamped clk_delay + clamped rise_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 2.002e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_dff output fall should use clamped clk_delay + clamped fall_delay, got {out:?}"
    );
}

#[test]
fn d_dff_accepts_official_async_ports_and_combines_clock_and_output_delays() {
    let result = run_temp_deck(
        "rspice-d-dff-official-delays",
        "0 0s 0s 0s 0s\n\
         1n 1s 1s 0s 0s\n\
         2n 0s 0s 0s 0s\n\
         3n 0s 1s 0s 0s\n\
         4n 0s 1s 1s 0s\n\
         4.5n 0s 1s 0s 0s\n\
         5n 0s 1s 0s 1s\n",
        "\
* d_dff official six-port interface and delay composition
a_src [data clk set reset] src
a_ff data clk set reset out nout ff
.model src d_source (input_file=\"stim.stim\")
.model ff d_dff (ic=0 clk_delay=200p set_delay=100p reset_delay=400p rise_delay=10p fall_delay=20p)
.end
",
        5.8e-9,
        50.0e-12,
    );

    let out = digital_tokens(&result, "out");
    let nout = digital_tokens(&result, "nout");
    assert!(
        out.iter()
            .any(|(time, token)| *time == 0.0 && token == "0s"),
        "d_dff ic=0 should initialize out low at t=0, got {out:?}"
    );
    assert!(
        nout.iter()
            .any(|(time, token)| *time == 0.0 && token == "1s"),
        "d_dff ic=0 should initialize nout high at t=0, got {nout:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 1.210e-9).abs() <= 1.0e-18 && token == "1s"),
        "rising clock should sample data high after clk_delay + rise_delay, got {out:?}"
    );
    assert!(
        nout.iter()
            .any(|(time, token)| (*time - 1.220e-9).abs() <= 1.0e-18 && token == "0s"),
        "rising clock should drive nout low after clk_delay + fall_delay, got {nout:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 3.220e-9).abs() <= 1.0e-18 && token == "0s"),
        "rising clock should sample data low after clk_delay + fall_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 4.110e-9).abs() <= 1.0e-18 && token == "1s"),
        "async set should drive out high after set_delay + rise_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 5.420e-9).abs() <= 1.0e-18 && token == "0s"),
        "async reset should drive out low after reset_delay + fall_delay, got {out:?}"
    );
}

#[test]
fn d_tff_accepts_official_async_ports_and_combines_clock_and_output_delays() {
    let result = run_temp_deck(
        "rspice-d-tff-official-delays",
        "0 1s 0s 0s 0s\n\
         1n 1s 1s 0s 0s\n\
         2n 1s 0s 0s 0s\n\
         3n 1s 1s 0s 0s\n\
         4n 0s 1s 1s 0s\n\
         4.5n 0s 1s 0s 0s\n\
         5n 0s 1s 0s 1s\n",
        "\
* d_tff official six-port interface and delay composition
a_src [toggle clk set reset] src
a_ff toggle clk set reset out nout ff
.model src d_source (input_file=\"stim.stim\")
.model ff d_tff (ic=0 clk_delay=200p set_delay=100p reset_delay=400p rise_delay=10p fall_delay=20p)
.end
",
        5.8e-9,
        50.0e-12,
    );

    let out = digital_tokens(&result, "out");
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 1.210e-9).abs() <= 1.0e-18 && token == "1s"),
        "t=1 rising clock should toggle out high after clk_delay + rise_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 3.220e-9).abs() <= 1.0e-18 && token == "0s"),
        "second t=1 rising clock should toggle out low after clk_delay + fall_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 4.110e-9).abs() <= 1.0e-18 && token == "1s"),
        "async set should drive out high after set_delay + rise_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 5.420e-9).abs() <= 1.0e-18 && token == "0s"),
        "async reset should drive out low after reset_delay + fall_delay, got {out:?}"
    );
}

#[test]
fn d_jkff_accepts_official_ports_and_combines_delays() {
    let result = run_temp_deck(
        "rspice-d-jkff-official-delays",
        "0 0s 0s 0s 0s 0s\n\
         1n 1s 0s 1s 0s 0s\n\
         2n 1s 1s 0s 0s 0s\n\
         3n 1s 1s 1s 0s 0s\n\
         4n 0s 0s 1s 1s 0s\n\
         4.5n 0s 0s 1s 0s 0s\n\
         5n 0s 0s 1s 0s 1s\n",
        "\
* d_jkff official seven-port interface and delay composition
a_src [j k clk set reset] src
a_ff j k clk set reset out nout ff
.model src d_source (input_file=\"stim.stim\")
.model ff d_jkff (ic=0 clk_delay=200p set_delay=100p reset_delay=400p rise_delay=10p fall_delay=20p)
.end
",
        5.8e-9,
        50.0e-12,
    );

    let out = digital_tokens(&result, "out");
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 1.210e-9).abs() <= 1.0e-18 && token == "1s"),
        "J=1/K=0 rising clock should set out after clk_delay + rise_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 3.220e-9).abs() <= 1.0e-18 && token == "0s"),
        "J=1/K=1 rising clock should toggle out low after clk_delay + fall_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 4.110e-9).abs() <= 1.0e-18 && token == "1s"),
        "async set should drive out high after set_delay + rise_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 5.420e-9).abs() <= 1.0e-18 && token == "0s"),
        "async reset should drive out low after reset_delay + fall_delay, got {out:?}"
    );
}

#[test]
fn d_srff_accepts_official_ports_and_combines_delays() {
    let result = run_temp_deck(
        "rspice-d-srff-official-delays",
        "0 0s 0s 0s 0s 0s\n\
         1n 1s 0s 1s 0s 0s\n\
         2n 0s 1s 0s 0s 0s\n\
         3n 0s 1s 1s 0s 0s\n\
         4n 0s 0s 1s 1s 0s\n\
         4.5n 0s 0s 1s 0s 0s\n\
         5n 0s 0s 1s 0s 1s\n",
        "\
* d_srff official seven-port interface and delay composition
a_src [s r clk set reset] src
a_ff s r clk set reset out nout ff
.model src d_source (input_file=\"stim.stim\")
.model ff d_srff (ic=0 clk_delay=200p set_delay=100p reset_delay=400p rise_delay=10p fall_delay=20p)
.end
",
        5.8e-9,
        50.0e-12,
    );

    let out = digital_tokens(&result, "out");
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 1.210e-9).abs() <= 1.0e-18 && token == "1s"),
        "S=1/R=0 rising clock should set out after clk_delay + rise_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 3.220e-9).abs() <= 1.0e-18 && token == "0s"),
        "S=0/R=1 rising clock should reset out after clk_delay + fall_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 4.110e-9).abs() <= 1.0e-18 && token == "1s"),
        "async set should drive out high after set_delay + rise_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 5.420e-9).abs() <= 1.0e-18 && token == "0s"),
        "async reset should drive out low after reset_delay + fall_delay, got {out:?}"
    );
}

#[test]
fn d_srlatch_accepts_official_async_ports_and_combines_input_and_output_delays() {
    let result = run_temp_deck(
        "rspice-d-srlatch-official-delays",
        "0 0s 0s 0s 0s 0s\n\
         1n 1s 0s 1s 0s 0s\n\
         2n 0s 1s 1s 0s 0s\n\
         3n 0s 1s 1s 1s 0s\n\
         3.5n 1s 0s 1s 0s 0s\n\
         4n 1s 0s 1s 0s 1s\n",
        "\
* d_srlatch official seven-port interface and delay composition
a_src [s r enable set reset] src
a_latch s r enable set reset out nout latch
.model src d_source (input_file=\"stim.stim\")
.model latch d_srlatch (ic=0 enable_delay=200p sr_delay=300p set_delay=100p reset_delay=400p rise_delay=10p fall_delay=20p)
.end
",
        4.8e-9,
        50.0e-12,
    );

    let out = digital_tokens(&result, "out");
    let nout = digital_tokens(&result, "nout");
    assert!(
        out.iter()
            .any(|(time, token)| *time == 0.0 && token == "0s"),
        "d_srlatch ic=0 should initialize out low at t=0, got {out:?}"
    );
    assert!(
        nout.iter()
            .any(|(time, token)| *time == 0.0 && token == "1s"),
        "d_srlatch ic=0 should initialize nout high at t=0, got {nout:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 1.210e-9).abs() <= 1.0e-18 && token == "1s"),
        "enable transition should drive out high after enable_delay + rise_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 2.320e-9).abs() <= 1.0e-18 && token == "0s"),
        "S/R input transition should drive out low after sr_delay + fall_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 3.110e-9).abs() <= 1.0e-18 && token == "1s"),
        "async set should drive out high after set_delay + rise_delay, got {out:?}"
    );
    assert!(
        out.iter()
            .any(|(time, token)| (*time - 4.420e-9).abs() <= 1.0e-18 && token == "0s"),
        "async reset should drive out low after reset_delay + fall_delay, got {out:?}"
    );
}

#[test]
fn d_osc_uses_controlled_frequency_table_and_initial_phase() {
    let result = run_temp_deck(
        "rspice-d-osc-frequency",
        "",
        "\
* d_osc schedules strong digital transitions from controlled frequency
vctrl ctrl 0 0
aosc ctrl [out] osc
.model osc d_osc (cntl_array=[0 1] freq_array=[1g 1g] duty_cycle=0.25 init_phase=0)
.end
",
        1.25e-9,
        500.0e-12,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 0.0).abs() <= 1.0e-18 && token == "0s"),
        "d_osc init_phase=0 should initialize low at t=0, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 0.75e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_osc duty_cycle=0.25 at 1GHz should rise at 0.75ns, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.0e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_osc duty_cycle=0.25 at 1GHz should fall at 1.0ns, got {trace:?}"
    );
}

#[test]
fn d_pwm_interpolates_duty_cycle_table_for_transition_times() {
    let result = run_temp_deck(
        "rspice-d-pwm-duty",
        "",
        "\
* d_pwm schedules digital transitions from interpolated duty cycle
vctrl ctrl 0 0
apwm ctrl [out] pwm
.model pwm d_pwm (cntl_array=[-1 1] dc_array=[0.25 0.75] frequency=1g init_phase=0)
.end
",
        1.75e-9,
        500.0e-12,
    );

    let trace = digital_tokens(&result, "out");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 0.0).abs() <= 1.0e-18 && token == "0s"),
        "d_pwm init_phase=0 should initialize low at t=0, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 0.5e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_pwm control=0 should interpolate duty cycle 0.5 and rise at 0.5ns, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.0e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_pwm control=0 should fall at 1.0ns for a 1GHz period, got {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.5e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_pwm should keep the interpolated 50 percent duty cycle across periods, got {trace:?}"
    );
}

#[test]
fn d_source_schedules_stimulus_times_as_breakpoints() {
    let result = run_temp_deck(
        "rspice-d-source-breakpoints",
        "0 0s\n1n 1s\n2n 0s\n",
        "\
* d_source should force transient stops at stimulus event times
a_src [d] src
.model src d_source (input_file=\"stim.stim\")
.end
",
        3.0e-9,
        5.0e-9,
    );

    let trace = digital_tokens(&result, "d");
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 1.0e-9).abs() <= 1.0e-18 && token == "1s"),
        "d_source must schedule the 1ns stimulus event as a transient breakpoint: {trace:?}"
    );
    assert!(
        trace
            .iter()
            .any(|(time, token)| (*time - 2.0e-9).abs() <= 1.0e-18 && token == "0s"),
        "d_source must schedule the 2ns stimulus event as a transient breakpoint: {trace:?}"
    );
}

#[test]
fn d_source_reaches_dac_bridge_independent_of_instance_order() {
    let result = run_temp_deck(
        "rspice-d-source-reversed",
        "0 0s\n1n 1s\n2n 0s\n",
        "\
* d_source should not depend on instance order
a_dac [d] [out] dac
a_src [d] src
.model src d_source (input_file=\"stim.stim\")
.model dac dac_bridge (out_low=0 out_high=5 out_undef=2.5 t_rise=1p t_fall=1p)
rload out 0 1k
.end
",
        2.0e-9,
        100.0e-12,
    );
    let out = transient_node_series(&result, "out");
    let at_event = max_between(&result.time, out, 1.01e-9, 1.2e-9);
    assert!(
        at_event > 4.9,
        "reversed instance order should propagate the 1ns d_source event before stamping, got {at_event}"
    );
}

#[test]
fn dac_bridge_initial_high_uses_target_not_default_ramp_from_zero() {
    let result = run_temp_deck(
        "rspice-d-source-initial-high",
        "0 1s\n",
        "\
* dac_bridge initial high should resolve immediately
a_src [d] src
a_dac [d] [out] dac
.model src d_source (input_file=\"stim.stim\")
.model dac dac_bridge (out_low=0 out_high=5 out_undef=2.5)
rload out 0 1k
.end
",
        200.0e-12,
        20.0e-12,
    );
    let out = transient_node_series(&result, "out");
    let early_min = min_between(&result.time, out, 0.0, 200.0e-12);
    assert!(
        early_min > 4.9,
        "initial high d_source row should not ramp from 0 V during the first transient window, min={early_min}"
    );
}

#[test]
fn dac_bridge_interrupted_ramp_starts_new_ramp_at_event_value() {
    let result = run_temp_deck(
        "rspice-d-source-interrupted-ramp",
        "0 0s\n250p 1s\n500p 0s\n",
        "\
* dac_bridge interrupted ramp continuity
a_src [d] src
a_dac [d] [out] dac
.model src d_source (input_file=\"stim.stim\")
.model dac dac_bridge (out_low=0 out_high=5 out_undef=2.5 t_rise=1n t_fall=1n)
rload out 0 1k
.end
",
        900.0e-12,
        50.0e-12,
    );
    let out = transient_node_series(&result, "out");
    let at_fall_event = value_near_time(&result.time, out, 500.0e-12);
    assert!(
        at_fall_event > 1.2 && at_fall_event < 1.3,
        "falling event should start from the rising ramp value at 500ps, got {at_fall_event}"
    );
    let completed_fall = value_near_time(&result.time, out, 750.0e-12);
    assert!(
        completed_fall.abs() < 1.0e-9,
        "ngspice uses the full-scale fall slope, so the interrupted 1.25 V fall should complete at 750ps; got {completed_fall}; times={:?}",
        result.time
    );
}

#[test]
fn dac_bridge_schedules_ramp_completion_breakpoint_like_ngspice() {
    let result = run_temp_deck(
        "rspice-dac-ramp-completion-breakpoint",
        "0 0s\n1n 1s\n",
        "\
* dac_bridge schedules a breakpoint when the analog ramp reaches its target
a_src [d] src
a_dac [d] [out] dac
.model src d_source (input_file=\"stim.stim\")
.model dac dac_bridge (out_low=0 out_high=5 out_undef=2.5 t_rise=750p t_fall=750p)
rload out 0 1k
.end
",
        2.5e-9,
        2.0e-9,
    );
    let out = transient_node_series(&result, "out");
    let completion = value_near_time(&result.time, out, 1.75e-9);
    assert!(
        (completion - 5.0).abs() < 1.0e-9,
        "dac_bridge should land on the 1.75 ns ramp completion breakpoint with out=5 V, got {completion}; times={:?}",
        result.time
    );
}

// ---------------------------------------------------------------------------
// The accepted-sample hook and the event state it publishes
// ---------------------------------------------------------------------------

/// One call of `AbortSignal::observe_transient_sample`, recorded verbatim.
struct LiveSample {
    /// The accepted time the call reports.
    time: f64,
    /// How many accepted points the run had written when the call was made.
    accepted_points: usize,
    /// Every node's voltage in the reported row, `None` for a node output
    /// projection did not retain.
    voltages: Vec<Option<f64>>,
    /// Committed digital event codes, node ids resolved through `node_names`.
    digital: Vec<(String, DigitalEventCode)>,
    /// Committed real event values, node ids resolved through `node_names`.
    real: Vec<(String, f64)>,
}

/// An abort signal that never aborts and keeps every sample it is shown.
///
/// Live streaming is this hook's only consumer, and what it needs is that the
/// event state published at an accepted point is that point's own. The tests
/// below hold the engine to that by replaying the hook's view and demanding it
/// reproduce the result's own event traces exactly — a hook that fired before
/// the snapshot of its own step would reproduce them shifted one step late.
#[derive(Default)]
struct LiveSampleRecorder {
    samples: Mutex<Vec<LiveSample>>,
}

impl AbortSignal for LiveSampleRecorder {
    fn is_aborted(&self) -> bool {
        false
    }

    fn observe_transient_sample(&self, sample: TransientSample<'_>) {
        let name_of = |node_id: usize| -> String {
            node_id
                .checked_sub(1)
                .and_then(|index| sample.node_names.get(index))
                .cloned()
                // Unreachable through a deck: the ids come from the same node
                // table. Spelled rather than panicked so a broken resolution
                // rule fails the trace comparison instead of the solve.
                .unwrap_or_else(|| format!("<node {node_id}>"))
        };
        self.samples
            .lock()
            .expect("live sample recorder")
            .push(LiveSample {
                time: sample.time,
                accepted_points: sample.points,
                voltages: (0..sample.node_names.len())
                    .map(|node| sample.row.node_voltage(node))
                    .collect(),
                digital: sample
                    .digital_values
                    .iter()
                    .map(|&(node_id, value)| (name_of(node_id), value))
                    .collect(),
                real: sample
                    .real_values
                    .iter()
                    .map(|&(node_id, value)| (name_of(node_id), value))
                    .collect(),
            });
    }
}

/// Run a transient with the accepted-sample hook recording.
fn run_observed(deck: &str, tstop: f64, max_step: f64) -> (TransientResult, Vec<LiveSample>) {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let recorder = LiveSampleRecorder::default();
    let result = Engine::default()
        .run_tran_with_abort(&netlist, tstop, max_step, &recorder)
        .expect("transient solves");
    let samples = recorder.samples.into_inner().expect("live sample recorder");
    (result, samples)
}

/// Every accepted point is reported once, in order, with that point's own
/// analog view.
///
/// `accepted_points` is the length of the result's time column as the call saw
/// it, so requiring `index + 1` says the call is about the point just pushed: a
/// hook that fired before the point was recorded would see one fewer, and a
/// second hook on any accept path would repeat a length.
fn assert_one_hook_call_per_accepted_point(result: &TransientResult, samples: &[LiveSample]) {
    assert_eq!(
        samples.len(),
        result.time.len(),
        "the hook must fire exactly once per accepted point"
    );
    for (index, sample) in samples.iter().enumerate() {
        let accepted_time = result.time[index];
        assert_eq!(
            sample.time.to_bits(),
            accepted_time.to_bits(),
            "hook call {index} reported t={:e}, the result's point {index} is t={accepted_time:e}",
            sample.time
        );
        assert_eq!(
            sample.accepted_points,
            index + 1,
            "hook call {index} saw {} accepted points, so it did not report point {index}",
            sample.accepted_points
        );
        assert_eq!(
            sample.voltages.len(),
            result.voltages.len(),
            "hook call {index} reported a different node count from the result"
        );
        for (node, column) in result.voltages.iter().enumerate() {
            assert_eq!(
                sample.voltages[node],
                column.get(index).copied(),
                "hook call {index} disagrees with the result about node '{}'",
                result.node_names[node]
            );
        }
    }
}

/// The change-compressed history of one digital node, as the hook published it.
///
/// `record_digital_snapshot` writes a trace point only when a node's committed
/// value differs from the one it last wrote, so compressing the hook's view the
/// same way makes the two directly comparable. Any disagreement is the hook
/// publishing a different value, or the same value at a different accepted
/// time, from the one the result kept.
fn hook_digital_history(samples: &[LiveSample], node: &str) -> Vec<(f64, DigitalEventCode)> {
    let mut history: Vec<(f64, DigitalEventCode)> = Vec::new();
    for sample in samples {
        for (name, value) in &sample.digital {
            if !name.eq_ignore_ascii_case(node) {
                continue;
            }
            if history.last().is_some_and(|(_, held)| held == value) {
                continue;
            }
            history.push((sample.time, *value));
        }
    }
    history
}

/// The change-compressed history of one real event node, as the hook saw it.
fn hook_real_history(samples: &[LiveSample], node: &str) -> Vec<(f64, f64)> {
    let mut history: Vec<(f64, f64)> = Vec::new();
    for sample in samples {
        for (name, value) in &sample.real {
            if !name.eq_ignore_ascii_case(node) {
                continue;
            }
            if history.last().is_some_and(|(_, held)| held == value) {
                continue;
            }
            history.push((sample.time, *value));
        }
    }
    history
}

/// A node whose trace is shorter than this proves nothing about staleness: a
/// value that never moves reads the same whichever step the hook took it from.
const LEAST_INTERESTING_TRACE_POINTS: usize = 5;

/// The hook carries the committed value as its event code, so the trace's
/// four-state value is encoded the same way before the two are compared. That
/// is the encoding the result document, the GUI worker contract and the UI
/// evidence type already agree on, so it is what a live consumer would decode.
fn assert_hook_matches_digital_trace(result: &TransientResult, samples: &[LiveSample], node: &str) {
    let recorded: Vec<(f64, DigitalEventCode)> = result
        .digital_trace_named(node)
        .unwrap_or_else(|| panic!("digital trace {node} missing from {:?}", result.node_names))
        .iter()
        .map(|point| (point.time, DigitalEventCode(point.value.event_code())))
        .collect();
    assert!(
        recorded.len() >= LEAST_INTERESTING_TRACE_POINTS,
        "node {node} must move for this to test anything, its trace is {recorded:?}"
    );
    assert_eq!(
        hook_digital_history(samples, node),
        recorded,
        "the hook's view of digital node {node} is not the history the result kept"
    );
}

fn assert_hook_matches_real_trace(result: &TransientResult, samples: &[LiveSample], node: &str) {
    let recorded: Vec<(f64, f64)> = result
        .real_trace_named(node)
        .unwrap_or_else(|| panic!("real trace {node} missing from {:?}", result.node_names))
        .iter()
        .map(|point| (point.time, point.value))
        .collect();
    assert!(
        recorded.len() >= LEAST_INTERESTING_TRACE_POINTS,
        "node {node} must move for this to test anything, its trace has {} points",
        recorded.len()
    );
    assert_eq!(
        hook_real_history(samples, node),
        recorded,
        "the hook's view of real node {node} is not the history the result kept"
    );
}

/// A clock crossing into the event world and back, in both event kinds.
///
/// `clk` is analog and toggles; `d` is its digitised copy; `q` is `d` inverted
/// a third of a nanosecond later; `watched` carries `clk` as a real event value
/// and so moves at every accepted step. The inverter's delay is what makes this
/// deck test staleness rather than coincidence: `q` changes at accepted points
/// that are not the ones `d` changes at, so a hook publishing the previous
/// step's committed state would place the two sets of changes at wrong — and
/// different — times.
const EVENT_STATE_DECK: &str = "\
* an analog clock crossing into the digital world and back, watched in real
vclk clk 0 pulse(0 3.3 1n 0.2n 0.2n 4n 8n)
rclk clk 0 1k
aobs clk watched obs
.model obs v_to_real
aadc [clk] [d] adc
.model adc adc_bridge (in_low=1.0 in_high=2.0)
ainv [d] [q] inv
.model inv d_inverter (rise_delay=0.3n fall_delay=0.3n)
adac [q] [out] dac
.model dac dac_bridge (out_low=0 out_high=3.3 t_rise=0.2n t_fall=0.2n)
rout out 0 1k
cout out 0 0.5p
";

fn event_state_deck(cards: &str) -> String {
    format!("{EVENT_STATE_DECK}{cards}.end\n")
}

#[test]
fn the_accepted_sample_hook_publishes_this_points_committed_event_state() {
    let (result, samples) = run_observed(&event_state_deck(""), 4.0e-8, 2.0e-10);

    assert_one_hook_call_per_accepted_point(&result, &samples);
    // The initial point is a hook call like any other, and it is the first.
    assert_eq!(
        samples
            .first()
            .expect("the run accepted at least one point")
            .accepted_points,
        1,
        "the initial point must be reported"
    );

    for node in ["d", "q"] {
        assert_hook_matches_digital_trace(&result, &samples, node);
    }
    assert_hook_matches_real_trace(&result, &samples, "watched");
}

#[test]
fn suppressed_event_tracing_leaves_the_hook_firing_with_empty_event_slices() {
    let (result, samples) = run_observed(
        &event_state_deck(".control\nesave none\n.endc\n"),
        4.0e-8,
        2.0e-10,
    );

    assert!(
        result.digital_traces.is_empty() && result.real_traces.is_empty(),
        "esave none should suppress event trace output"
    );
    // The analog half of the sample is unchanged, point for point, and the
    // event half is empty rather than absent: the hook still fires.
    assert_one_hook_call_per_accepted_point(&result, &samples);
    assert!(
        samples
            .iter()
            .all(|sample| sample.digital.is_empty() && sample.real.is_empty()),
        "a run that traces no events must publish no event state"
    );
    assert!(
        samples
            .iter()
            .all(|sample| sample.voltages.iter().any(Option::is_some)),
        "the analog view must survive event tracing being off"
    );
}

//=============================================================================
// The analog namespace of an event-only net (R2.15)
//=============================================================================

/// A net only the event domain resolves publishes no voltage, in a build with
/// no Verilog-A feature at all.
///
/// `d` and `q` are the adc output and the inverter output: no analog element,
/// and no code model's analog port, reaches either, so the only thing the MNA
/// system holds for them is the placeholder row every assembly closes with
/// `v = 0` to restore rank. That row is a rank repair, not a level, and
/// publishing it as `V(d)` published 0 V for a net that was toggling.
///
/// `watched` is the real-valued twin of the same rule, and `clk`/`out` are the
/// control: both are loaded, so both keep an analog channel. Every name stays
/// in `node_names`, because the event traces are named through it.
#[test]
fn an_event_only_net_publishes_no_voltage_and_keeps_its_name() {
    let netlist = Netlist::parse(&event_state_deck("")).expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 4.0e-8, 2.0e-10)
        .expect("transient solves");

    for name in ["d", "q", "watched", "clk", "out"] {
        assert!(
            result
                .node_names
                .iter()
                .any(|node| node.eq_ignore_ascii_case(name)),
            "{name} must keep its MNA name, got {:?}",
            result.node_names
        );
    }
    for digital_only in ["d", "q"] {
        assert!(
            transient_node_series(&result, digital_only).is_empty(),
            "{digital_only} carries logic, not a voltage, but published {} samples",
            transient_node_series(&result, digital_only).len()
        );
        assert!(
            !digital_tokens(&result, digital_only).is_empty(),
            "{digital_only} must still reach the result as logic"
        );
        assert!(
            result.event_only_node_kind(digital_only).is_some(),
            "the result-side test must recognise {digital_only}"
        );
    }
    assert!(
        transient_node_series(&result, "watched").is_empty(),
        "a real-valued event net has no voltage either"
    );
    assert!(
        !real_event_values(&result, "watched").is_empty(),
        "the real event trace is that net's carrier"
    );
    // The result-side test has to recognise the real-valued twin too: the
    // typed document, the measurement signal table and the bindings all decide
    // through it, and a predicate that only knows the digital domain leaves a
    // real-only net publishing an empty `V()` channel nothing refuses.
    assert_eq!(
        result.event_only_node_kind("watched"),
        Some(EventOnlyNetKind::Real),
        "a real-only event net must be recognised, and as the real domain"
    );
    for digital_only in ["d", "q"] {
        assert_eq!(
            result.event_only_node_kind(digital_only),
            Some(EventOnlyNetKind::Digital),
            "{digital_only} is owned by the digital domain"
        );
    }
    for loaded in ["clk", "out"] {
        assert!(
            !transient_node_series(&result, loaded).is_empty(),
            "{loaded} is loaded and keeps its analog channel"
        );
        assert!(
            result.event_only_node_kind(loaded).is_none(),
            "{loaded} is not event-only"
        );
    }
}

/// Every carrier the refusal recommends is a spelling that really exists.
///
/// The defect this pins is the one a wrong hint causes: the author who is told
/// to read `D(q)` writes it, and the surface named has no such column. So both
/// halves of the sentence are checked against the surfaces that produce them —
/// the flattened projection every exported table is built from, and the
/// rawfile event plots — for both event domains, on the run that raised it.
#[test]
fn the_refusals_carriers_are_spellings_the_export_surfaces_really_publish() {
    let netlist = Netlist::parse(&event_state_deck("")).expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 4.0e-8, 2.0e-10)
        .expect("transient solves");

    let digital = rspice_core::analysis::transient::event_only_voltage_refusal(
        "q",
        EventOnlyNetKind::Digital,
        EventTraceSurface::Result,
    );
    let real = rspice_core::analysis::transient::event_only_voltage_refusal(
        "watched",
        EventOnlyNetKind::Real,
        EventTraceSurface::Result,
    );
    assert!(digital.contains("D(q)"), "{digital}");
    assert!(real.contains("E(watched)"), "{real}");

    // `D(q)` is a column of the projection the CSV, HDF5 and table exporters
    // are all built from.
    let projected = rspice_core::execution::transient_projection_signals(&result)
        .expect("the run projects onto export signals");
    let columns: Vec<&str> = projected
        .iter()
        .map(|signal| signal.descriptor().display_name())
        .collect();
    assert!(
        columns
            .iter()
            .any(|column| column.eq_ignore_ascii_case("D(q)")),
        "the flattened projection must publish D(q), got {columns:?}"
    );
    assert!(
        !columns
            .iter()
            .any(|column| column.eq_ignore_ascii_case("V(q)")),
        "and no voltage column for the same net, got {columns:?}"
    );

    // `E(watched)` is the variable a rawfile event plot declares, and it
    // parses back to the net it names.
    let mut raw = Vec::new();
    rspice_core::io::write_event_plots(
        &mut raw,
        &rspice_core::execution::transient_event_plots(&result.digital_traces, &result.real_traces),
        &[],
        rspice_core::io::RawFormat::Ascii,
    )
    .expect("the run's event histories write as rawfile plots");
    let text = String::from_utf8(raw.clone()).expect("an ASCII rawfile is text");
    for spelling in ["D(q)", "E(watched)"] {
        assert!(
            text.to_ascii_lowercase()
                .contains(&spelling.to_ascii_lowercase()),
            "the rawfile must declare {spelling}, got:\n{text}"
        );
    }
    let file = rspice_core::io::parse_raw_plots_bytes_with_limits(
        &raw,
        rspice_core::resource::ResourceLimits::default(),
    )
    .expect("the rawfile parses back");
    let decoded = rspice_core::execution::decode_event_plots(&file).expect("the plots decode");
    assert!(
        decoded
            .digital_traces
            .iter()
            .any(|trace| trace.node_name.eq_ignore_ascii_case("q")),
        "D(q) must parse back to the net q"
    );
    assert!(
        decoded
            .real_traces
            .iter()
            .any(|trace| trace.node_name.eq_ignore_ascii_case("watched")),
        "E(watched) must parse back to the net watched"
    );
}

/// A deck that names no ground is classified too.
///
/// The build classifies which nodes an analog stamp reaches. When the
/// reference of a deck that never named `0` was chosen after that, by
/// renumbering every node, dropping the classification at the renumbering left
/// every such deck unclassified, which silently restored the pinned 0 V column
/// for every event-only net it has — the fix off for a whole class of decks,
/// with no symptom but the wrong number. The converter only senses `clk`, so
/// the deck connects node 0 nowhere and takes `vss` as its reference.
#[test]
fn a_deck_with_no_named_ground_still_leaves_its_event_nets_out_of_the_namespace() {
    let netlist = Netlist::parse(
        "\
* no node is named 0 or gnd: the build picks vss as the reference
vclk clk vss pulse(0 3.3 1n 0.2n 0.2n 4n 8n)
rclk clk vss 1k
aadc [clk] [d] adc
.model adc adc_bridge (in_low=1.0 in_high=2.0)
ainv [d] [q] inv
.model inv d_inverter (rise_delay=0.3n fall_delay=0.3n)
.end
",
    )
    .expect("groundless deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 2.0e-8, 2.0e-10)
        .expect("transient solves");

    assert!(
        !result.time.is_empty(),
        "the run must produce samples for the assertion to mean anything"
    );
    for event_only in ["d", "q"] {
        assert!(
            transient_node_series(&result, event_only).is_empty(),
            "{event_only} kept a voltage column of {} samples in a deck without node 0",
            transient_node_series(&result, event_only).len()
        );
        assert!(
            result.event_only_node_kind(event_only).is_some(),
            "{event_only} must be recognised as event-only in a deck without node 0"
        );
    }
    assert!(
        !transient_node_series(&result, "clk").is_empty(),
        "the loaded analog node keeps its channel in the same deck"
    );
}

/// A typed `.SAVE V()` of an event-only net is refused; a bare save is not.
///
/// `.save q` and the command line's `--save q` are raw selections, and a raw
/// name is exactly what event retention answers to, so that spelling keeps the
/// trace and is left alone. `.save v(q)` is the typed spelling, which event
/// retention explicitly does not answer to: it kept nothing at all and said
/// nothing, so the author got neither the voltage nor the trace.
#[test]
fn a_typed_save_of_an_event_only_net_is_refused_and_a_bare_save_is_not() {
    let netlist = Netlist::parse(&event_state_deck(".save v(q)\n")).expect("typed save parses");
    let error = Engine::default()
        .run_tran(&netlist, 4.0e-8, 2.0e-10)
        .expect_err("a typed save of an event-only net must be refused");
    let rendered = error.to_string().to_ascii_uppercase();
    assert!(
        rendered.contains("AN EVENT-ONLY NET"),
        "the typed save must meet the one sentence, got: {rendered}"
    );

    let netlist = Netlist::parse(&event_state_deck(".save q\n")).expect("bare save parses");
    let result = Engine::default()
        .run_tran(&netlist, 4.0e-8, 2.0e-10)
        .expect("a bare save selects the trace and is not refused");
    assert!(
        !digital_tokens(&result, "q").is_empty(),
        "a bare save of an event-only net retains the carrier it does have"
    );
    assert!(
        transient_node_series(&result, "q").is_empty(),
        "and still publishes no voltage for it"
    );
}

/// A bare `.MEAS ... FIND q` names the net without an accessor, and meets the
/// same sentence after the run.
///
/// The pre-run refusal sees a card's typed dependencies, and a bare symbol is
/// not one, so this spelling used to come back as "Signal 'q' not found" — a
/// diagnosis that sends the author looking for a typo in a net that exists and
/// was recorded.
#[test]
fn a_bare_measure_operand_naming_an_event_only_net_meets_the_same_sentence() {
    let netlist = Netlist::parse(&event_state_deck(
        ".meas tran first_q find q when v(out)=1.0\n",
    ))
    .expect("measure deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 4.0e-8, 2.0e-10)
        .expect("the run itself is not refused");
    let measurements = rspice_core::analysis::evaluate_tran_measurements(&netlist, &result);
    let errors: Vec<String> = measurements
        .iter()
        .filter_map(|measurement| measurement.error.clone())
        .collect();
    // Case-insensitively, because the resolver names the net as the parser's
    // upper-case namespace spells it.
    assert!(
        errors.iter().any(|error| {
            let rendered = error.to_ascii_uppercase();
            rendered.contains("AN EVENT-ONLY NET") && rendered.contains("(D(Q); DIGITAL_EVENTS(")
        }),
        "the miss must carry the one sentence and the carrier, got {errors:?}"
    );
    assert!(
        !errors.iter().any(|error| error.contains("not found")),
        "and must not still read as an unknown signal, got {errors:?}"
    );
}

/// An authored `V()` of an event-only XSPICE net is refused before the run,
/// naming the carrier that does exist.
#[test]
fn an_authored_voltage_of_an_event_only_net_is_refused_with_its_carrier() {
    let netlist =
        Netlist::parse(&event_state_deck(".print tran v(q)\n")).expect("probe deck parses");
    let error = Engine::default()
        .run_tran(&netlist, 4.0e-8, 2.0e-10)
        .expect_err("an authored V() of an event-only net must be refused");
    // The card, the operand, and one sentence. Compared case-insensitively
    // because the sentence names the net as the circuit spells it, and the
    // parser's namespace is upper-case.
    let rendered = error.to_string().to_ascii_uppercase();
    for expected in [
        "OUTPUT OPERAND 0 'V(Q)'",
        "AT LINE 14",
        "AN EVENT-ONLY NET: IT CARRIES EVENT VALUES, NOT A VOLTAGE",
        "(D(Q); DIGITAL_EVENTS('Q'))",
    ] {
        assert!(
            rendered.contains(expected),
            "the refusal must mention {expected:?}, got: {rendered}"
        );
    }
}

/// A loaded node that carries an event identity keeps `V()` and `D()` both,
/// and a raw save of it retains both.
///
/// This is the boundary the namespace rule must not cross. `mix` is driven and
/// loaded, so the analog system really does solve it; the auto-bridge planted
/// for `a_digital`'s digital input registers a digital identity on the same
/// node. A raw `.SAVE` selects the voltage as well as the event trace — which
/// is why "voltage column empty AND an event trace present" is an
/// unambiguous test for an event-only net: no save shape produces that pair
/// for a hybrid.
#[test]
fn a_loaded_net_with_an_event_identity_keeps_its_voltage_and_its_trace() {
    let netlist = Netlist::parse(
        "\
* one loaded electrical node with a digital identity of its own
v1 mix 0 pulse(0 3.3 1n 0.2n 0.2n 4n 8n)
r1 mix 0 1k
a_digital [mix] converted dtr
.model dtr d_to_real
.save mix
.end
",
    )
    .expect("hybrid deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 2.0e-8, 2.0e-10)
        .expect("transient solves");

    assert!(
        !transient_node_series(&result, "mix").is_empty(),
        "a raw save of a loaded hybrid node must retain its voltage"
    );
    assert!(
        !digital_tokens(&result, "mix").is_empty(),
        "the same raw save must retain its digital trace"
    );
    assert!(
        result.event_only_node_kind("mix").is_none(),
        "a hybrid node is not event-only"
    );
}

/// A switch and a controlled source read their controlling pair as a
/// voltage, so a digital output only such a control reads gets the bridge
/// any other analog reader gets.
///
/// The controlling pairs were missing from the nodes analog devices use, so
/// no bridge was planted: `dosc` had no voltage, the switch it clocks stayed
/// open for the whole run and the source it controls stayed at 0 V.
#[test]
fn a_switch_and_a_controlled_source_follow_the_digital_output_on_their_controls() {
    let netlist = Netlist::parse(
        "\
* a clock that only a switch control and a controlling pair read
vc cntl 0 0.5
aosc cntl dosc osc1
.model osc1 d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] duty_cycle=0.5 init_phase=0 rise_delay=1e-10 fall_delay=1e-10)
vdd vdd 0 1
r1 vdd a 1k
s1 a 0 dosc 0 swm
.model swm sw vt=0.5 vh=0.1 ron=1 roff=1e9
e1 b 0 dosc 0 1
r2 b 0 1k
.end
",
    )
    .expect("switch deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 2.0e-6, 1.0e-8)
        .expect("transient solves");

    let a = transient_node_series(&result, "a");
    let b = transient_node_series(&result, "b");
    let at = |series: &[f64], time: f64| {
        let index = result
            .time
            .iter()
            .position(|&t| t >= time)
            .expect("the run reaches the sample");
        series[index]
    };
    // The clock is low over the first half period and high over the second.
    for (time, high) in [
        (0.25e-6, false),
        (0.75e-6, true),
        (1.25e-6, false),
        (1.75e-6, true),
    ] {
        let (a, b) = (at(a, time), at(b, time));
        if high {
            assert!(
                a < 0.01,
                "the closed switch pulls `a` low at {time:e} s: {a}"
            );
            assert!(b > 3.0, "`b` follows the high clock at {time:e} s: {b}");
        } else {
            assert!(
                a > 0.99,
                "the open switch leaves `a` high at {time:e} s: {a}"
            );
            assert!(
                b.abs() < 0.01,
                "`b` follows the low clock at {time:e} s: {b}"
            );
        }
    }
}

/// An expression-controlled switch's `CONTROL` and a capacitor's value
/// expression read node voltages, so a digital output only one of them reads
/// gets the bridge any other analog reader gets, whichever card comes first.
///
/// The expressions' node references were missing from the nodes analog
/// devices use, so no bridge was planted: the switch never moved and the
/// capacitor kept the value it has at 0 V on `dosc`.
#[test]
fn a_switch_control_or_a_capacitor_value_expression_follows_the_digital_output_it_reads() {
    const CLOCK: &str = "\
vc cntl 0 0.5
aosc cntl dosc osc1
.model osc1 d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] duty_cycle=0.5 init_phase=0 rise_delay=1e-10 fall_delay=1e-10)
";
    const SWITCH: &str = "\
vdd vdd 0 1
r1 vdd a 1k
s1 a 0 swm control={v(dosc)}
.model swm sw ron=1 roff=1e9 on=2 off=1
";
    const CAPACITOR: &str = "\
vq q 0 pulse(0 10 0 1n 1n 1 2)
rq q c 10k
c1 c 0 c={1n+1n*v(dosc)}
";
    for (reader, cards) in [("switch", SWITCH), ("capacitor", CAPACITOR)] {
        for (order, deck) in [
            (
                "clock first",
                format!("* {reader} after the clock\n{CLOCK}{cards}.end\n"),
            ),
            (
                "clock last",
                format!("* {reader} before the clock\n{cards}{CLOCK}.end\n"),
            ),
        ] {
            let netlist = Netlist::parse(&deck).expect("deck parses");
            let result = Engine::default()
                .run_tran(&netlist, 2.0e-6, 1.0e-8)
                .expect("transient solves");
            let index_at = |time: f64| {
                result
                    .time
                    .iter()
                    .position(|&t| t >= time)
                    .expect("the run reaches the sample")
            };
            if reader == "switch" {
                let a = transient_node_series(&result, "a");
                // The clock is low over the first half period and high over
                // the second.
                for (time, high) in [
                    (0.25e-6, false),
                    (0.75e-6, true),
                    (1.25e-6, false),
                    (1.75e-6, true),
                ] {
                    let a = a[index_at(time)];
                    if high {
                        assert!(
                            a < 0.01,
                            "{order}: the closed switch pulls `a` low at {time:e} s: {a}"
                        );
                    } else {
                        assert!(
                            a > 0.99,
                            "{order}: the open switch leaves `a` high at {time:e} s: {a}"
                        );
                    }
                }
                continue;
            }
            let q = transient_node_series(&result, "q");
            let c = transient_node_series(&result, "c");
            // The capacitance over a window inside one clock phase: the
            // charging current through `rq` over the slope of `c`.
            let capacitance = |from: f64, to: f64| {
                let (i, j) = (index_at(from), index_at(to));
                let mid = index_at(0.5 * (from + to));
                let current = (q[mid] - c[mid]) / 10.0e3;
                current * (result.time[j] - result.time[i]) / (c[j] - c[i])
            };
            let low = capacitance(1.1e-6, 1.4e-6);
            let high = capacitance(1.6e-6, 1.9e-6);
            assert!(
                (low - 1.0e-9).abs() < 0.05e-9,
                "{order}: `c1` is 1 nF with the clock low: {low:e}"
            );
            assert!(
                high > 3.0 * low,
                "{order}: `c1` grows with the high clock: {high:e} against {low:e}"
            );
        }
    }
}

/// Every element that reads a node voltage through an expression reads a
/// digital output nothing else reads through the bridge any analog reader
/// gets, and follows the clock as its closed form says: behavioral sources,
/// the E and G VALUE, TABLE, POLY, LAPLACE and FREQ forms, a behavioral
/// resistor, a source whose value is an expression, and an
/// expression-controlled switch inside a subcircuit.
#[test]
fn every_expression_reader_follows_the_digital_output_it_reads() {
    const CLOCK: &str = "\
vc cntl 0 0.5
aosc cntl dosc osc1
.model osc1 d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] duty_cycle=0.5 init_phase=0 rise_delay=1e-10 fall_delay=1e-10)
";
    const SWITCH: &str = "\
vdd vdd 0 1
rp vdd a 1k
.subckt sw2 in n
s1 n 0 swm control={v(in)}
.ends
x1 dosc a sw2
.model swm sw ron=1 roff=1e9 on=0.6 off=0.4
";
    // Each reader's cards, and `V(a)` as a function of `V(dosc)`.
    type Reader = (&'static str, &'static str, fn(f64) -> f64);
    let readers: [Reader; 13] = [
        ("B voltage", "b1 a 0 v={v(dosc)}\nrl a 0 1\n", |d| d),
        ("B current", "b1 0 a i={v(dosc)}\nrl a 0 1\n", |d| d),
        ("E VALUE", "e1 a 0 value={v(dosc)}\nrl a 0 1\n", |d| d),
        (
            "E TABLE",
            "e1 a 0 table {v(dosc)} = (0,0) (1,1)\nrl a 0 1\n",
            |d| d.clamp(0.0, 1.0),
        ),
        ("E POLY", "e1 a 0 poly(1) dosc 0 0 1\nrl a 0 1\n", |d| d),
        ("G VALUE", "g1 0 a value={v(dosc)}\nrl a 0 1\n", |d| d),
        (
            "G TABLE",
            "g1 0 a table {v(dosc)} = (0,0) (1,1)\nrl a 0 1\n",
            |d| d.clamp(0.0, 1.0),
        ),
        ("G POLY", "g1 0 a poly(1) dosc 0 0 1\nrl a 0 1\n", |d| d),
        // A 1 ns pole, settled long before each sample.
        (
            "E LAPLACE",
            "e1 a 0 laplace {v(dosc)} = {1/(1+s*1n)}\nrl a 0 1\n",
            |d| d,
        ),
        (
            "E FREQ",
            "e1 a 0 freq {v(dosc)} = (0 0 0) (1e12 0 0)\nrl a 0 1\n",
            |d| d,
        ),
        (
            "behavioral resistor",
            "vdd vdd 0 1\nrp vdd a 1k\nr1 a 0 r={1k*(1+v(dosc))}\n",
            |d| (1.0 + d) / (2.0 + d),
        ),
        ("source value", "v1 a 0 {v(dosc)}\nrl a 0 1\n", |d| d),
        ("switch in a subcircuit", SWITCH, |d| {
            if d > 0.5 {
                1.0 / 1001.0
            } else {
                1.0e9 / (1.0e9 + 1.0e3)
            }
        }),
    ];
    for (reader, cards, closed_form) in readers {
        let deck = format!("* {reader} reads the clock\n{CLOCK}{cards}.end\n");
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let result = Engine::default()
            .run_tran(&netlist, 2.0e-6, 1.0e-8)
            .unwrap_or_else(|error| panic!("{reader}: transient solves: {error}"));
        let a = transient_node_series(&result, "a");
        let dosc = transient_node_series(&result, "dosc");
        // The clock is low over the first half period and high over the
        // second.
        for (time, high) in [
            (0.25e-6, false),
            (0.75e-6, true),
            (1.25e-6, false),
            (1.75e-6, true),
        ] {
            let index = result
                .time
                .iter()
                .position(|&t| t >= time)
                .expect("the run reaches the sample");
            let d = dosc[index];
            assert_eq!(
                d > 1.0,
                high,
                "{reader}: the bridged clock at {time:e} s: {d}"
            );
            let expected = closed_form(d);
            assert!(
                (a[index] - expected).abs() <= 1e-6 * expected.abs().max(1.0),
                "{reader}: V(a) at {time:e} s is {} against {expected} with V(dosc) {d}",
                a[index]
            );
        }
    }
}

//=============================================================================
// The same rule at a solved DC point (R2.15 part C)
//=============================================================================

/// A deck whose digital half is reached from a plain DC source, so that `.op`
/// and `.dc` both have something to solve.
const DC_EVENT_DECK: &str = "\
* a dc level crossing into the digital world and back
vin in 0 1.5
rin in 0 1k
aobs in watched obs
.model obs v_to_real
aadc [in] [d] adc
.model adc adc_bridge (in_low=1.0 in_high=2.0)
ainv [d] [q] inv
.model inv d_inverter (rise_delay=0.3n fall_delay=0.3n)
adac [q] [out] dac
.model dac dac_bridge (out_low=0 out_high=3.3 t_rise=0.2n t_fall=0.2n)
rout out 0 1k
";

fn dc_event_deck(cards: &str) -> String {
    format!("{DC_EVENT_DECK}{cards}.end\n")
}

fn node_index(names: &[String], name: &str) -> usize {
    names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} missing from {names:?}"))
}

/// An operating point publishes no voltage for an event-only net, and says so
/// rather than leaving a zero to be read as one.
///
/// `d` and `q` are the adc output and the inverter output and `watched` is
/// the real-valued twin: no analog element and no code model's analog port
/// reaches any of them, so each owns only the placeholder row the assembly
/// closes with `v = 0`. Before this rule, `.op` published that row — `D`, `Q`
/// and `WATCHED` all read 0.0 while `IN` read 1.5 and `OUT` read 1.65, the
/// mid-rail the dac holds because the inverter's state at t = 0 is unknown.
/// The names stay, because the two namespaces have to agree with the
/// transient's; the values do not.
#[test]
fn an_operating_point_publishes_no_voltage_for_an_event_only_net() {
    let netlist = Netlist::parse(&dc_event_deck("")).expect("deck parses");
    let operating_point = Engine::default()
        .run_dc_op(&netlist)
        .expect("the operating point solves");

    for (name, kind) in [
        ("d", EventOnlyNetKind::Digital),
        ("q", EventOnlyNetKind::Digital),
        ("watched", EventOnlyNetKind::Real),
    ] {
        let index = node_index(&operating_point.node_names, name);
        assert_eq!(
            operating_point.event_only_node_kind(index),
            Some(kind),
            "{name} is owned by one event domain and the mask must name it"
        );
        assert_eq!(
            operating_point.try_voltage(index),
            None,
            "{name} has no voltage to answer with"
        );
        assert_eq!(
            operating_point.try_voltage_named(name),
            None,
            "and the name resolves to the same absence"
        );
    }
    for analog in ["in", "out"] {
        let index = node_index(&operating_point.node_names, analog);
        assert!(
            operating_point.event_only_node_kind(index).is_none(),
            "{analog} is an analog node"
        );
        assert!(
            operating_point.try_voltage(index).is_some(),
            "{analog} keeps its solved level"
        );
    }
    // Ground is never masked, whatever the deck does.
    assert_eq!(operating_point.try_voltage(0), Some(0.0));

    // The typed document is the surface every frontend reads, so the absence
    // has to be an absence there too: no descriptor at all, not an
    // unprojected one.
    let signals = rspice_core::execution::operating_point_projection_signals(&operating_point)
        .expect("the point projects onto export signals");
    let columns: Vec<&str> = signals
        .iter()
        .map(|signal| signal.descriptor().display_name())
        .collect();
    for absent in ["V(D)", "V(Q)", "V(WATCHED)"] {
        assert!(
            !columns
                .iter()
                .any(|column| column.eq_ignore_ascii_case(absent)),
            "{absent} must not be an operating-point column, got {columns:?}"
        );
    }
    assert!(
        columns
            .iter()
            .any(|column| column.eq_ignore_ascii_case("V(OUT)")),
        "the analog nodes still publish theirs, got {columns:?}"
    );
}

/// The same rule at every point of a `.DC` sweep, which re-settles the
/// discrete state per point and so has a different value to publish at each.
///
/// Before this rule the sweep published `D=0.0 Q=0.0 WATCHED=0.0` at all four
/// points while `OUT` correctly walked 3.3, 3.3, 0.0, 0.0 as the input
/// crossed the adc's thresholds — the digital half was working and only its
/// publication was wrong.
#[test]
fn a_dc_sweep_publishes_no_voltage_column_for_an_event_only_net() {
    let netlist = Netlist::parse(&dc_event_deck("")).expect("deck parses");
    let sweep = Engine::default()
        .run_dc_sweep(&netlist, "vin", 0.0, 3.0, 1.0)
        .expect("the sweep solves");
    assert_eq!(sweep.len(), 4, "four sweep points");

    for (sweep_value, point) in &sweep {
        for name in ["d", "q", "watched"] {
            let index = node_index(&point.node_names, name);
            assert!(
                point.event_only_node_kind(index).is_some(),
                "at vin={sweep_value} the sweep published V({name}) as {}",
                point.node_voltages[index]
            );
            assert_eq!(point.try_voltage(index), None);
        }
        assert!(
            point.try_voltage_named("out").is_some(),
            "the analog output is published at every point"
        );
    }

    // Every export table of the sweep is built from each point's projection
    // inventory, so the column set is what a reader actually gets.
    for (sweep_value, point) in &sweep {
        let signals = rspice_core::execution::operating_point_projection_signals(point)
            .expect("the point projects onto export signals");
        let columns: Vec<&str> = signals
            .iter()
            .map(|signal| signal.descriptor().display_name())
            .collect();
        for absent in ["V(D)", "V(Q)", "V(WATCHED)"] {
            assert!(
                !columns
                    .iter()
                    .any(|column| column.eq_ignore_ascii_case(absent)),
                "{absent} must not be a DC sweep column at vin={sweep_value}, got {columns:?}"
            );
        }
        assert!(
            columns
                .iter()
                .any(|column| column.eq_ignore_ascii_case("V(OUT)")),
            "the analog nodes still publish theirs, got {columns:?}"
        );
    }
}

/// An authored DC output card that names an event-only net is refused before
/// the analysis solves anything, with the one sentence.
///
/// The card asserted that `V(q)` is a number this run can produce. It is not,
/// and the only thing the run could put in that column is the placeholder
/// row's zero, so the refusal happens where the card and the circuit are both
/// in hand — exactly as the transient refuses the same card.
#[test]
fn an_authored_dc_card_naming_an_event_only_net_is_refused() {
    for (cards, wanted) in [
        (".dc vin 0 3 1\n.print dc v(q)\n", "q"),
        (".dc vin 0 3 1\n.plot dc v(watched)\n", "watched"),
        (".op\n.print op v(d)\n", "d"),
    ] {
        let netlist = Netlist::parse(&dc_event_deck(cards)).expect("deck parses");
        let engine = Engine::default();
        let refusal = if cards.starts_with(".op") {
            engine.run_dc_op(&netlist).err()
        } else {
            engine.run_dc_sweep(&netlist, "vin", 0.0, 3.0, 1.0).err()
        }
        .unwrap_or_else(|| panic!("{cards} must be refused"))
        .to_string();
        assert!(
            refusal.contains("an event-only net"),
            "the refusal must be the one sentence, got {refusal}"
        );
        assert!(
            refusal.contains(&format!("V({wanted})")),
            "and it must name the operand, got {refusal}"
        );
        assert!(
            refusal.contains("a transient run's"),
            "and the accessor it recommends must be one this class does not \
             pretend to have, got {refusal}"
        );
    }
}

/// A bare `.MEASURE DC` operand naming an event-only net meets the same
/// sentence after the run.
///
/// A bare `q` is not an accessor call, so it is not among the card's typed
/// dependencies and the pre-run refusal never sees it. The measurement
/// resolver's signal table deliberately holds no entry for the net, so the
/// miss lands here — and "Signal 'q' not found" would be the wrong diagnosis,
/// because the net is not missing, its voltage is.
#[test]
fn a_bare_dc_measurement_operand_naming_an_event_only_net_meets_the_sentence() {
    let netlist = Netlist::parse(&dc_event_deck(".dc vin 0 3 1\n.measure dc probe max q\n"))
        .expect("deck parses");
    let sweep = Engine::default()
        .run_dc_sweep(&netlist, "vin", 0.0, 3.0, 1.0)
        .expect("the sweep solves");
    let measurements = rspice_core::analysis::evaluate_dc_measurements(&netlist, &sweep);
    let probe = measurements
        .iter()
        .find(|measurement| measurement.name.eq_ignore_ascii_case("probe"))
        .expect("the deck authors one measurement");
    let error = probe
        .error
        .as_deref()
        .expect("a measurement over an event-only net cannot produce a value");
    // The resolver reports the canonical spelling of the net, which is the
    // upper-cased MNA name, so the carrier is named in that case too.
    assert!(
        error.contains("an event-only net")
            && error.to_ascii_uppercase().contains("D(Q)")
            && error.contains("a transient run's"),
        "the miss must be rewritten into the one sentence, got {error}"
    );
}

/// Every carrier the DC refusal recommends is a spelling that really exists,
/// on an object a reader can actually reach.
///
/// A solved DC point carries no event trace of its own, so naming its own
/// accessor would recommend a method that does not exist at all — the same
/// defect as naming the wrong class's. The sentence therefore names the
/// transient run's accessor and says whose it is, and this checks both halves
/// against the run that has them.
#[test]
fn the_dc_refusals_carriers_name_a_surface_that_really_publishes_them() {
    let digital = rspice_core::analysis::transient::event_only_voltage_refusal(
        "q",
        EventOnlyNetKind::Digital,
        EventTraceSurface::SolvedPoint,
    );
    let real = rspice_core::analysis::transient::event_only_voltage_refusal(
        "watched",
        EventOnlyNetKind::Real,
        EventTraceSurface::SolvedPoint,
    );
    assert!(
        digital.contains("a transient run's digital_events('q')"),
        "{digital}"
    );
    assert!(
        real.contains("a transient run's real_trace('watched')"),
        "{real}"
    );
    assert!(digital.contains("D(q)"), "{digital}");
    assert!(real.contains("E(watched)"), "{real}");

    // And that transient run really does carry both, under those names.
    let netlist = Netlist::parse(&dc_event_deck("")).expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 4.0e-8, 2.0e-10)
        .expect("transient solves");
    assert!(
        result.digital_trace_named("q").is_some(),
        "the digital carrier the sentence names"
    );
    assert!(
        result.real_trace_named("watched").is_some(),
        "and the real one"
    );
}

/// The seconds a diagnostic prints after `label`, as in `t=1.1e-8s`.
fn seconds_after(text: &str, label: &str) -> f64 {
    let start = text
        .find(label)
        .unwrap_or_else(|| panic!("`{label}` is missing: {text}"))
        + label.len();
    let rest = &text[start..];
    let end = rest.find('s').expect("a time ends in its unit");
    rest[..end]
        .parse()
        .unwrap_or_else(|error| panic!("`{}`: {error}: {text}", &rest[..end]))
}

/// **A Newton failure an edge caused names the edge and the converter.**
///
/// `bn` has no solution once `n` is driven above 1 V: below it no current
/// flows and the node would sit at the D/A level, above it 1 A flows and the
/// node would be far below 1 V. So the run fails on the D/A's 1 ps ramp after
/// `din` rises, and the failure says which edge, who drove it, and which
/// converter turned it into a step too fast for the load.
#[test]
fn a_newton_failure_on_a_dac_ramp_names_the_edge_and_the_converter() {
    let deck = "* a d/a step into a node with no solution above 1 V\n\
                vin ain 0 pulse(0 1 10n 1p 1p 100n 200n)\n\
                a0 [ain] [din] adc1\n\
                .model adc1 adc_bridge(in_low=0.4 in_high=0.6)\n\
                a1 [din] [q] dac1\n\
                .model dac1 dac_bridge(out_low=0 out_high=3.3 t_rise=1e-12 t_fall=1e-12)\n\
                rq q n 20\n\
                bn n 0 i = v(n) > 1 ? 1 : 0\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let error = Engine::default()
        .run_tran(&netlist, 20.0e-9, 1.0e-9)
        .expect_err("the node has no solution after the edge")
        .to_string();
    // Instance and node names print canonically, in upper case.
    let lowered = error.to_lowercase();
    for expected in [
        "on net `din` 0s -> 1s at t=",
        "driven by a0",
        "into converter a1 (dac_bridge: t_rise=1e-12, t_fall=1e-12, out_low=0, out_high=3.3)",
    ] {
        assert!(lowered.contains(expected), "missing `{expected}`: {error}");
    }
    assert!(
        !error.contains("ideal"),
        "a 1 ps ramp is not an ideal step: {error}"
    );
    // The A/D publishes 1 ns after its input crosses during the 1 ps rise at
    // 10 ns, and the failed step lies on the D/A's 1 ps ramp after that.
    let edge = seconds_after(&error, "1s at t=");
    let failed = seconds_after(&error, "the failed step to t=");
    assert!(
        (11.0e-9..11.001e-9).contains(&edge),
        "edge at {edge:e}: {error}"
    );
    assert!(
        failed > edge && failed - edge <= 1.0e-12,
        "failed at {failed:e}, edge at {edge:e}: {error}"
    );
}

/// ngspice's two models that take their outputs from an outside program are
/// known by name and refused where the deck places one, before anything is
/// solved: at the card's own line, saying why and what to write instead. A
/// model card nothing places is no reason to refuse a deck.
#[test]
fn a_model_that_runs_an_outside_program_is_refused_at_its_card() {
    let refusal = |deck: &str| {
        let netlist = Netlist::parse(deck).expect("the deck parses");
        match Engine::default().build_circuit(&netlist) {
            Err(rspice_core::SimulationError::UnsupportedCapability(refusal)) => refusal,
            Err(error) => panic!("a refusal by capability, got {error}"),
            Ok(_) => panic!("the deck must be refused:\n{deck}"),
        }
    };
    for (deck, line, instance, model) in [
        (
            "* a model card, and an A-card three lines on\n\
             .model dut d_cosim simulation=\"ivlng\" sim_args=[\"adc\"]\n\
             .model up d_pullup\n\
             aup din up\n\
             adut [din] [dout] dut\n.end\n",
            5,
            "ADUT",
            "d_cosim",
        ),
        (
            "* in a subcircuit\n\
             .subckt peer clk q delay=1n\n\
             aproc [clk] clk null [q] worker\n\
             .model worker d_process(process_file=\"worker|\" clk_delay={delay})\n\
             .ends\n\
             x1 a b peer\n.end\n",
            3,
            "x1.APROC",
            "d_process",
        ),
        (
            "* the model's own name\naproc [clk] clk null [q] D_PROCESS\n.end\n",
            2,
            "APROC",
            "d_process",
        ),
    ] {
        let refusal = refusal(deck);
        assert_eq!(refusal.capability, "netlist.code_model.outside_program");
        assert_eq!(
            refusal.location.as_ref().map(|location| location.line),
            Some(line),
            "{refusal}"
        );
        assert_eq!(refusal.instance.as_deref(), Some(instance), "{refusal}");
        for said in [
            format!("in ngspice, the code model {model} takes its outputs from an outside"),
            "RSpice runs no outside program".to_owned(),
            "load".to_owned(),
            ".hdl \"<file>.v\"".to_owned(),
            "with an X-card".to_owned(),
        ] {
            assert!(
                refusal.detail.contains(&said),
                "missing {said:?}: {refusal}"
            );
        }
    }

    let unused = Netlist::parse(
        "* nothing places either model\n\
         .model dut d_cosim simulation=\"ivlng\"\n\
         .model worker d_process(process_file=\"worker\")\n\
         r1 a 0 1k\nv1 a 0 1\n.end\n",
    )
    .expect("the deck parses");
    Engine::default()
        .run_dc_op(&unused)
        .expect("a model card alone runs nothing");
}

/// A 2 kHz nco (`mult_factor` makes the half period `5e-4` exactly) behind a
/// 1 ns DAC, beside a 1 kHz PULSE whose rising corners `0.5m + k * 1m` fall
/// just before the nco's chained toggles `sum 5e-4` from the eleventh on:
/// 1.7e-18 s before it, growing to 1.4e-17 s by the 39th. Each gap is inside
/// the breakpoint schedule's merge tolerance at a 1 us or 10 us maximum step,
/// so the toggle's request is absorbed into the corner and the step lands
/// early.
const NCO_BESIDE_PULSE_CORNERS: &str = "\
* nco toggles a hair after PULSE corners
vz z 0 dc 0
a0 [z z z z z z z] [n0 n1 n2 n3 n4 n5 n6] adc1
.model adc1 adc_bridge(in_low=0.3 in_high=0.7)
a1 [n0 n1 n2 n3 n4 n5 n6] dout nco1
.model nco1 nco(delay=1e-9 mult_factor=244.62497767797078)
a2 [dout] [aout] dac1
.model dac1 dac_bridge(out_low=0 out_high=1 out_undef=0.5 t_rise=1e-9 t_fall=1e-9)
r1 aout 0 1k
v2 p 0 pulse(0 1 0.5m 1n 1n 0.2m 1m)
r2 p 0 1k
.end
";

/// Each time `values` crosses `level`, interpolated linearly between the
/// accepted points either side of it, as `.meas ... cross=` counts them.
fn level_crossings(times: &[f64], values: &[f64], level: f64) -> Vec<f64> {
    times
        .windows(2)
        .zip(values.windows(2))
        .filter_map(|(time, value)| {
            let (before, after) = (value[0] - level, value[1] - level);
            ((before < 0.0 && after >= 0.0) || (before > 0.0 && after <= 0.0))
                .then(|| time[0] + (time[1] - time[0]) * before / (before - after))
        })
        .collect()
}

/// How long after each nominal toggle `j * 0.5 ms` the DAC output crosses its
/// midpoint: the nco's 1 ns delay plus half the 1 ns ramp, 1.5 ns, at every
/// edge whose phase is kept.
fn nco_edge_delays(result: &TransientResult) -> Vec<f64> {
    level_crossings(&result.time, transient_node_series(result, "aout"), 0.5)
        .into_iter()
        .enumerate()
        .map(|(index, crossing)| crossing - (index + 1) as f64 * 0.5e-3)
        .collect()
}

fn assert_nco_keeps_its_phase(label: &str, result: &TransientResult, edges: usize) {
    let delays = nco_edge_delays(result);
    assert_eq!(delays.len(), edges, "{label}: crossings {delays:?}");
    for (index, delay) in delays.iter().enumerate() {
        assert!(
            (delay - 1.5e-9).abs() <= 1.0e-13,
            "{label}: edge {} crosses {delay:e} s after its nominal toggle, not 1.5 ns: \
             {delays:?}",
            index + 1
        );
    }
}

#[test]
fn an_nco_toggle_absorbed_into_an_earlier_pulse_corner_keeps_its_phase() {
    let netlist = Netlist::parse(NCO_BESIDE_PULSE_CORNERS).expect("deck parses");
    // At a 1 us maximum step the merge tolerance (1e-16) is what absorbs the
    // toggle; at 10 us (1e-15) it is so ten times over, while the floor alone
    // (1e-16) would still leave a 3e-16 absorption unhandled.
    for max_step in [1.0e-6, 10.0e-6] {
        let result = Engine::default()
            .run_tran(&netlist, 20.0e-3, max_step)
            .expect("transient solves");
        assert_nco_keeps_its_phase(&format!("max step {max_step:e}"), &result, 39);
    }
}

#[test]
fn an_nco_toggle_keeps_its_phase_under_the_xyce_schedule() {
    // Xyce's merge tolerance is 1e-20, so nothing is absorbed early; the
    // window is the clock-relative floor alone and must change nothing.
    let netlist = Netlist::parse(NCO_BESIDE_PULSE_CORNERS).expect("deck parses");
    let result = Engine::new(rspice_core::engine::SimulationConfig {
        spice_dialect: rspice_core::engine::SpiceDialect::Xyce,
        ..rspice_core::engine::SimulationConfig::default()
    })
    .run_tran(&netlist, 20.0e-3, 1.0e-6)
    .expect("transient solves");
    assert_nco_keeps_its_phase("xyce", &result, 39);
}

#[test]
fn a_flip_flop_clocked_by_an_absorbed_oscillator_edge_dates_its_output_from_the_edge() {
    // The rising edges of d_osc, `0.5m + k * 1m` chained as `last + 5e-4`,
    // fall a hair after the PULSE's rising corners from the sixth on, as the
    // nco's do. A toggle flip-flop on that clock owes its output
    // `clk_delay + rise_delay` after each edge it sees.
    let netlist = Netlist::parse(
        "\
* d_osc edges a hair after PULSE corners clock a flip-flop
v1 cntl 0 dc 0.5
a1 cntl clk osc
.model osc d_osc(cntl_array=[0 1] freq_array=[1e3 1e3] duty_cycle=0.5 init_phase=0)
a2 nq clk NULL NULL q nq ff
.model ff d_dff(clk_delay=1e-9 rise_delay=1e-12 fall_delay=1e-12)
a3 [clk] [aclk] dac1
.model dac1 dac_bridge(out_low=0 out_high=1 out_undef=0.5 t_rise=1e-9 t_fall=1e-9)
r1 aclk 0 1k
v2 p 0 pulse(0 1 0.5m 1n 1n 0.2m 1m)
r2 p 0 1k
.end
",
    )
    .expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 20.0e-3, 1.0e-6)
        .expect("transient solves");
    let rising: Vec<f64> = digital_tokens(&result, "clk")
        .into_iter()
        .filter(|(time, token)| *time > 0.0 && token == "1s")
        .map(|(time, _)| time)
        .collect();
    let outputs: Vec<f64> = digital_tokens(&result, "q")
        .into_iter()
        .filter(|(time, _)| *time > 0.0)
        .map(|(time, _)| time)
        .collect();
    assert_eq!(rising.len(), 20, "rising clock edges {rising:?}");
    assert_eq!(outputs.len(), rising.len(), "q events {outputs:?}");
    let output_delay: f64 = 1.0e-9 + 1.0e-12;
    let offsets: Vec<f64> = rising
        .iter()
        .zip(&outputs)
        .map(|(edge, output)| output - (edge + output_delay))
        .collect();
    for (index, (edge, output)) in rising.iter().zip(&outputs).enumerate() {
        assert_eq!(
            output.to_bits(),
            (edge + output_delay).to_bits(),
            "rising edge {} at {edge:e}: q at {output:e}; every offset {offsets:?}",
            index + 1
        );
    }
}

#[test]
fn a_transient_operating_point_leaves_no_output_transition_pending() {
    // PREB and CLRB rise through diodes, so the operating point's first
    // loads see both low and the truth table asks for Q = QBAR = 1 a DELAY
    // later. Xyce loads a DIG device in its DCOP form all through the
    // transient's operating point: once PREB and CLRB settle high, Q holds
    // IC1 = 0 and nothing is left to happen at 20 ns. Xyce 7.10 gives
    // V(PREB_IN) = 2.32066153 V, and V(Q_OUT) = 0.0731671626 V and
    // V(QBAR_OUT) = 2.92668650 V at every point of the run.
    let netlist = Netlist::parse(
        "JKFF whose PREB and CLRB rise through diodes\n\
         V1 vp 0 3\n\
         D1 vp PREB_in DX\n\
         R3 PREB_in 0 10k\n\
         D2 vp CLRB_in DX\n\
         R4 CLRB_in 0 10k\n\
         V3 CLK_in 0 0\n\
         V4 J_in 0 0\n\
         V5 K_in 0 0\n\
         V_dpn dig_pn 0 3\n\
         UJKFF1 JKFF dig_pn 0 PREB_in CLRB_in CLK_in J_in K_in Q_out QBar_out DMOD IC1=0 IC2=1\n\
         R1 Q_out 0 100K\n\
         R2 QBar_out 0 100K\n\
         .model DX D(IS=1e-14)\n\
         .model DMOD DIG (CLO=1e-12 CHI=1e-12 S0RLO=5 S0RHI=200 S0TSW=5e-9\n\
         + S0VLO=-1 S0VHI=1.8 S1RLO=200 S1RHI=5 S1TSW=5e-9 S1VLO=1 S1VHI=3\n\
         + RLOAD=1000 CLOAD=1e-12 DELAY=20ns)\n\
         .end\n",
    )
    .expect("JKFF deck parses");
    let result = Engine::new(rspice_core::engine::SimulationConfig {
        spice_dialect: rspice_core::engine::SpiceDialect::Xyce,
        ..rspice_core::engine::SimulationConfig::default()
    })
    .run_tran(&netlist, 100e-9, 1e-9)
    .expect("JKFF transient runs");
    let series = |node: &str| transient_node_series(&result, node);
    // Check the load line with SI thermal voltage. The DIG input's
    // 1 kOhm load is in parallel with the external 10 kOhm resistor.
    let preb = series("preb_in")[0];
    let vt = 300.15 * 1.380_649e-23 / 1.602_176_634e-19;
    let drop = vt * (preb * (1.0 / 1_000.0 + 1.0 / 10_000.0) / 1e-14).ln_1p();
    assert!(
        (preb + drop - 3.0).abs() < 1e-6,
        "V(PREB_IN) at the operating point: {}",
        series("preb_in")[0]
    );
    for (index, time) in result.time.iter().enumerate() {
        let (q, qbar) = (series("q_out")[index], series("qbar_out")[index]);
        assert!(
            (q - 0.073_167_162_6).abs() < 1e-6 && (qbar - 2.926_686_50).abs() < 1e-6,
            "t = {time:e}: V(Q_OUT) = {q}, V(QBAR_OUT) = {qbar}"
        );
    }
}

/// v(out) of 1 kOhm into 1 pF driven through a 1 ns ramp from the most recent
/// 500 ns edge, rising on odd edges. Each edge starts from rest: 500 ns is
/// five hundred time constants.
fn rc_after_ramp_edges(time: f64) -> f64 {
    const TAU: f64 = 1.0e-9;
    const RAMP: f64 = 1.0e-9;
    const HALF_PERIOD: f64 = 500.0e-9;
    let edge = (time / HALF_PERIOD).floor();
    if edge < 1.0 {
        return 0.0;
    }
    let since = time - edge * HALF_PERIOD;
    let rise = if since <= RAMP {
        (since - TAU * (1.0 - (-since / TAU).exp())) / RAMP
    } else {
        1.0 - TAU / RAMP * ((RAMP / TAU).exp() - 1.0) * (-since / TAU).exp()
    };
    if edge as u64 % 2 == 1 {
        rise
    } else {
        1.0 - rise
    }
}

/// Accepted points, and the worst departure of v(out) from
/// [`rc_after_ramp_edges`] `delay` later, of a 20 us run of `drive` into
/// 1 kOhm and 1 pF.
fn ramp_edges_into_rc(prefix: &str, stimulus: &str, drive: &str, delay: f64) -> (usize, f64) {
    let result = run_temp_deck(
        prefix,
        stimulus,
        &format!("* {prefix}\n{drive}r1 dd out 1k\nc1 out 0 1p\n.end\n"),
        20.0e-6,
        // ngspice's default maximum step, a fiftieth of the span.
        0.4e-6,
    );
    let out = transient_node_series(&result, "out");
    let worst = result
        .time
        .iter()
        .zip(out)
        .map(|(&time, &value)| (value - rc_after_ramp_edges(time - delay)).abs())
        .fold(0.0, f64::max);
    (result.time.len(), worst)
}

/// A code model's D/A edge into a capacitor is stepped like the same edge
/// from a PULSE source.
///
/// Any code model used to hold the whole deck to the generic node-voltage
/// estimator, which the charge truncation of the capacitor makes redundant
/// here: an edge out of `dac_bridge` restarted at a few picoseconds and
/// regrew about 1.1 times a step for ten time constants. Over 2 ms the
/// `d_osc` and `d_source` decks took 389,896 and 375,896 points where the
/// PULSE twin takes 89,992; ngspice-46 takes 1.17 times its own twin
/// (102,120 and 102,388 against 87,192). A bridge drives the node from event
/// values and time alone, so the capacitor's truncation is the bound, as in
/// ngspice, and the decks now take 105,992 and 89,992.
#[test]
fn a_code_model_edge_into_a_capacitor_takes_the_steps_of_the_same_pulse_edge() {
    let (twin_points, twin_worst) = ramp_edges_into_rc(
        "rspice-ramp-edge-twin",
        "",
        "vd dd 0 pulse(0 1 500n 1n 1n 499n 1u)\n",
        0.0,
    );
    let stimulus: String = (0..=40)
        .map(|edge| format!("{:e} {}s\n", edge as f64 * 500.0e-9, edge % 2))
        .collect();
    let bridge = "abr [d] [dd] dac1\n\
                  .model dac1 dac_bridge(out_low=0 out_high=1 t_rise=1n t_fall=1n)\n";
    for (name, stimulus, driver) in [
        (
            "d_source",
            stimulus.as_str(),
            "asrc [d] src1\n.model src1 d_source(input_file=\"stim.stim\")\n",
        ),
        (
            "d_osc",
            "",
            "vc cntl 0 0.5\naosc cntl d osc1\n\
             .model osc1 d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] duty_cycle=0.5 \
             init_phase=0 rise_delay=1e-10 fall_delay=1e-10)\n",
        ),
    ] {
        let (points, worst) = ramp_edges_into_rc(
            &format!("rspice-ramp-edge-{name}"),
            stimulus,
            &format!("{driver}{bridge}"),
            0.0,
        );
        assert!(
            points as f64 <= 1.2 * twin_points as f64,
            "{name} into 1 pF took {points} points, more than 1.2 times the {twin_points} \
             of the same edges from a PULSE source"
        );
        assert!(
            worst <= twin_worst + 1.0e-3,
            "{name} into 1 pF departs from the closed form by {worst:e} V, the PULSE twin by \
             {twin_worst:e} V"
        );
    }
}

/// A lookup table behind an oscillator is stepped like the same edges from a
/// PULSE source, one nanosecond later.
///
/// The oscillator's own instants, the wake-up ahead of each transition and
/// the transition itself, are no step of any analog value here: the table
/// reads the oscillator, and only the table's output, a nanosecond on,
/// reaches the bridge. Each was a restart all the same, so the bridge's edge
/// a nanosecond later restarted again from the tenth of a step the first
/// restart left: over 2 ms `d_lut` and `d_genlut` took 127,988 points, 1.42
/// times the PULSE twin's 89,992, where ngspice-46 takes 1.17 times its own
/// (102,294 against 87,192). Ngspice lands on those instants without
/// restarting (`cm_event_queue`, `cm_analog_set_temp_bkpt`), and so does this
/// engine now.
#[test]
fn a_lookup_table_behind_an_oscillator_takes_the_steps_of_the_same_pulse_edge() {
    let (twin_points, twin_worst) = ramp_edges_into_rc(
        "rspice-table-edge-twin",
        "",
        "vd dd 0 pulse(0 1 500n 1n 1n 499n 1u)\n",
        0.0,
    );
    let oscillator = "vc cntl 0 0.5\naosc cntl dosc osc1\n\
                      .model osc1 d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] duty_cycle=0.5 \
                      init_phase=0 rise_delay=1e-10 fall_delay=1e-10)\n";
    let bridge = "abr [d] [dd] dac1\n\
                  .model dac1 dac_bridge(out_low=0 out_high=1 t_rise=1n t_fall=1n)\n";
    for (name, table) in [
        (
            "d_lut",
            "alut [dosc] d lut1\n\
             .model lut1 d_lut(rise_delay=1e-9 fall_delay=1e-9 table_values=\"01\")\n",
        ),
        (
            "d_genlut",
            "aglut [dosc] [d] glut1\n\
             .model glut1 d_genlut(rise_delay=[1e-9] fall_delay=[1e-9] table_values=\"01\")\n",
        ),
    ] {
        let (points, worst) = ramp_edges_into_rc(
            &format!("rspice-table-edge-{name}"),
            "",
            &format!("{oscillator}{table}{bridge}"),
            1.0e-9,
        );
        assert!(
            points as f64 <= 1.2 * twin_points as f64,
            "{name} behind d_osc into 1 pF took {points} points, more than 1.2 times the \
             {twin_points} of the same edges from a PULSE source"
        );
        assert!(
            worst <= twin_worst + 1.0e-3,
            "{name} behind d_osc into 1 pF departs from the closed form by {worst:e} V, the \
             PULSE twin by {twin_worst:e} V"
        );
    }
}

/// Two oscillators edge together: one into nothing analog, one into a D/A
/// bridge. Every edge steps the bridge's ramp, so every edge restarts the
/// integrator, whichever oscillator's event the queue holds first; the deck
/// is stepped as the bridged oscillator alone is, bit for bit, in either card
/// order. The landing rule used to read only the first event of an instant,
/// so with the idle oscillator first each ramp began on a landing that kept
/// the integration order and the step across it.
#[test]
fn an_idle_clock_edging_with_a_bridged_one_leaves_its_edges_restarts() {
    let oscillator = |name: &str, node: &str| {
        format!(
            "{name} cntl {node} osc1\n.model osc1 d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] \
             duty_cycle=0.5 init_phase=0 rise_delay=1e-10 fall_delay=1e-10)\n"
        )
    };
    let bridged = format!(
        "{}abr [cb] [dd] dac1\n\
         .model dac1 dac_bridge(out_low=0 out_high=1 t_rise=1n t_fall=1n)\n",
        oscillator("aoscb", "cb")
    );
    let idle = "aosca cntl ca osc1\n";
    let deck = |cards: &str| {
        format!("* two clocks\nvc cntl 0 0.5\n{cards}r1 dd out 1k\nc1 out 0 1p\n.end\n")
    };
    let run = |prefix: &str, cards: &str| {
        let result = run_temp_deck(prefix, "", &deck(cards), 20.0e-6, 400.0e-9);
        let out = result.node_index_named("out").expect("V(out) is recorded");
        let volts = result
            .try_voltage_waveform(out)
            .expect("node index in range")
            .to_vec();
        (result.time, volts)
    };
    let alone = run("rspice-two-clocks-alone", &bridged);
    for (order, cards) in [
        ("idle first", format!("{idle}{bridged}")),
        ("bridged first", format!("{bridged}{idle}")),
    ] {
        let (times, volts) = run("rspice-two-clocks", &cards);
        assert_eq!(
            times.len(),
            alone.0.len(),
            "{order}: {} points, the bridged clock alone {}",
            times.len(),
            alone.0.len()
        );
        assert_eq!(times, alone.0, "{order}: the accepted times");
        assert_eq!(volts, alone.1, "{order}: V(out)");
    }
}

/// The bidirectional bridge is both converters at once, as ngspice-46's
/// `bidi_bridge` is: its digital side always follows the analog input, from
/// the operating point on, and its analog side follows whatever else drives
/// the digital node. ngspice-46's eprint of `d` for each deck, run with a 5 ps
/// maximum step so that the threshold crossings, which both tools sample at
/// their analog time points, are not set by the step grid: a pulled-up line
/// reads 1 from the operating point, contends to U when another driver pulls
/// it low, follows that driver to 0 after its own fall delay, and holds its
/// own 0 without a gap when the other driver lets go.
fn assert_bidi_bridge_trace(deck: &str, tstop: f64, ngspice: &[(f64, &str)]) {
    let netlist = Netlist::parse(deck).expect("deck parses");
    for dialect in [
        rspice_core::engine::SpiceDialect::BestAvailable,
        rspice_core::engine::SpiceDialect::Ngspice,
    ] {
        let result = Engine::new(rspice_core::engine::SimulationConfig {
            spice_dialect: dialect,
            ..rspice_core::engine::SimulationConfig::default()
        })
        .run_tran(&netlist, tstop, 5.0e-12)
        .expect("transient solves");
        let mut trace: Vec<(f64, String)> = Vec::new();
        for (time, token) in digital_tokens(&result, "d") {
            if trace.last().is_none_or(|(_, last)| *last != token) {
                trace.push((time, token));
            }
        }
        assert_eq!(
            trace
                .iter()
                .map(|(_, token)| token.as_str())
                .collect::<Vec<_>>(),
            ngspice.iter().map(|(_, token)| *token).collect::<Vec<_>>(),
            "{dialect:?}: {trace:?}"
        );
        for ((time, token), (expected, _)) in trace.iter().zip(ngspice) {
            assert!(
                (time - expected).abs() <= 0.01e-9,
                "{dialect:?}: {token} at {time:e}, ngspice-46 at {expected:e}: {trace:?}"
            );
        }
    }
}

#[test]
fn bidi_bridge_follows_a_tristate_driver_and_holds_its_own_level_like_ngspice() {
    assert_bidi_bridge_trace(
        "\
* bidi_bridge pulled up, then a tristate driver pulls it low and lets go
vpu vpu 0 3.3
rpu vpu a 10k
ca a 0 1p
abidi [a] [d] bb1
.model bb1 bidi_bridge(direction=2 in_low=0.8 in_high=2.0 out_low=0 out_high=3.3 rise_delay=1n fall_delay=1n)
vdin vdin 0 0
ven ven 0 pulse(0 1 10n 0.1n 0.1n 15n 100n)
aad [vdin ven] [din en] adc1
.model adc1 adc_bridge(in_low=0.3 in_high=0.7 rise_delay=1p fall_delay=1p)
atri din en d tri1
.model tri1 d_tristate(delay=0.5n)
ada [d] [ad] dac1
.model dac1 dac_bridge(out_low=0 out_high=1 out_undef=0.5 t_rise=0.1n t_fall=0.1n)
rd ad 0 1k
.end
",
        60.0e-9,
        &[
            (0.0, "1s"),
            (10.5335e-9, "Us"),
            (11.931e-9, "0s"),
            (29.4375e-9, "Us"),
            (35.9751e-9, "1s"),
        ],
    );
}

#[test]
fn bidi_bridge_follows_an_open_collector_driver_like_ngspice() {
    assert_bidi_bridge_trace(
        "\
* bidi_bridge open-collector digital side, pull-up and a switch on the analog side
vpu vpu 0 3.3
rpu vpu a 10k
ca a 0 1p
s1 a 0 ctl 0 sw1
.model sw1 sw(vt=0.5 ron=100 roff=1e9)
vctl ctl 0 pulse(0 1 40n 0.1n 0.1n 20n 100n)
abidi [a] [d] bb1
.model bb1 bidi_bridge(direction=2 in_low=0.8 in_high=2.0 out_low=0 out_high=3.3 rise_delay=1n fall_delay=1n)
vdin vdin 0 pulse(1 0 10n 0.1n 0.1n 15n 100n)
aad [vdin] [din] adc1
.model adc1 adc_bridge(in_low=0.3 in_high=0.7 rise_delay=1p fall_delay=1p)
aoc din d oc1
.model oc1 d_open_c(open_delay=1n fall_delay=0.5n)
ada [d] [ad] dac1
.model dac1 dac_bridge(out_low=0 out_high=1 out_undef=0.5 t_rise=0.1n t_fall=0.1n)
rd ad 0 1k
.end
",
        80.0e-9,
        &[
            (0.0, "1s"),
            (10.5335e-9, "Us"),
            (11.931e-9, "0s"),
            (26.1335e-9, "Us"),
            (26.1735e-9, "0s"),
            (29.9411e-9, "Us"),
            (36.4787e-9, "1s"),
            (41.0725e-9, "Us"),
            (41.1675e-9, "0s"),
            (63.8275e-9, "Us"),
            (70.3701e-9, "1s"),
        ],
    );
}
