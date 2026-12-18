//! PSpice's digital/analog interface devices, the N and O lines, end to end.
//!
//! The expected values are worked from the PSpice Reference Guide's
//! description of the devices, since no PSpice runs here:
//!
//! - an O device's net takes the state whose voltage range holds its node's
//!   voltage, keeping its present state while that state's range still does,
//!   which with overlapping ranges is hysteresis;
//! - an N device drives its node through a resistor to each level node, and on
//!   a change of state both resistances move exponentially to the new state's
//!   over its switching time. Unloaded, with no capacitors, the node sits at
//!   the two resistors' divider of the level nodes at every instant.

use rspice_core::engine::{Engine, TransientResult};
use rspice_core::netlist::Netlist;

fn run(deck: &str, tstop: f64, max_step: f64) -> TransientResult {
    let netlist = Netlist::parse(deck).unwrap_or_else(|err| panic!("deck parses: {err}"));
    Engine::default()
        .run_tran(&netlist, tstop, max_step)
        .expect("transient solves")
}

/// The net's transitions after its first value, as `(time, token)`.
fn transitions(result: &TransientResult, node: &str) -> Vec<(f64, String)> {
    result
        .digital_trace_named(node)
        .unwrap_or_else(|| panic!("digital trace {node} missing from {:?}", result.node_names))
        .iter()
        .map(|point| (point.time, point.value.to_ngspice_token()))
        .skip(1)
        .collect()
}

fn voltages(result: &TransientResult, node: &str) -> Vec<(f64, f64)> {
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} missing from {:?}", result.node_names));
    result
        .time
        .iter()
        .copied()
        .zip(result.voltages[index].iter().copied())
        .collect()
}

/// A ramp up to 5 V over 10 ns and back, read by an O device whose ranges
/// overlap between 1.2 V and 1.4 V, and its net driven back out by an N device
/// between ground and a 5 V level node.
const RAMP_THROUGH_BOTH_DEVICES: &str = "\
* PSpice N and O devices
V1 a 0 PWL(0 0 10n 5 20n 0)
VDD vdd 0 5
O1 a 0 DO_T DGTLNET=d IO_T
N1 y 0 vdd DIN_T DGTLNET=d IO_T
.model DO_T DOUTPUT(S0NAME=\"0\" S0VLO=-1 S0VHI=1.4 S1NAME=\"1\" S1VLO=1.2 S1VHI=6)
.model DIN_T DINPUT(S0NAME=\"0\" S0TSW=1n S0RLO=10 S0RHI=1meg
+ S1NAME=\"1\" S1TSW=1n S1RLO=1meg S1RHI=10)
.end
";

/// The ramp is 0.5 V/ns up and down, and the steps are at most 10 ps.
const STEP: f64 = 10.0e-12;

#[test]
fn an_o_device_switches_where_its_present_state_range_ends() {
    let result = run(RAMP_THROUGH_BOTH_DEVICES, 20.0e-9, STEP);
    let edges = transitions(&result, "d");
    assert_eq!(
        edges
            .iter()
            .map(|(_, token)| token.as_str())
            .collect::<Vec<_>>(),
        ["1s", "0s"],
        "{edges:?}"
    );
    // State 0 holds up to 1.4 V, at 2.8 ns; state 1 holds down to 1.2 V, at
    // 17.6 ns. The device reads the voltage at accepted points, so each edge
    // is at the first point past the crossing.
    for ((time, _), crossing) in edges.iter().zip([2.8e-9, 17.6e-9]) {
        assert!(
            *time >= crossing - 1.0e-18 && *time <= crossing + STEP,
            "edge at {time:e} should follow the crossing at {crossing:e}: {edges:?}"
        );
    }
}

#[test]
fn an_n_device_moves_its_resistances_exponentially_over_the_switching_time() {
    let result = run(RAMP_THROUGH_BOTH_DEVICES, 20.0e-9, STEP);
    let edges = transitions(&result, "d");
    let (rise, fall) = (edges[0].0, edges[1].0);
    let tsw = 1.0e-9;
    // Rising, RLO goes 10 -> 1 Mohm and RHI 1 Mohm -> 10 geometrically, so
    // RHI/RLO = 1e5^(1 - 2p) at the fraction p of the switching time.
    let divider = |exponent: f64| 5.0 / (1.0 + 1.0e5_f64.powf(exponent));
    let expected = |time: f64| {
        let progress = |start: f64| ((time - start) / tsw).clamp(0.0, 1.0);
        if time < rise {
            divider(1.0)
        } else if time < fall {
            divider(1.0 - 2.0 * progress(rise))
        } else {
            divider(2.0 * progress(fall) - 1.0)
        }
    };
    let mut checked = 0;
    for (time, voltage) in voltages(&result, "y") {
        // The resistive divider is solved directly at each point.
        assert!(
            (voltage - expected(time)).abs() <= 1.0e-6,
            "V(y) at {time:e} is {voltage}, expected {}",
            expected(time)
        );
        checked += 1;
    }
    assert!(checked > 1000, "only {checked} points");
    // Halfway through each switch the resistors are equal.
    let near = |target: f64| {
        voltages(&result, "y")
            .into_iter()
            .min_by(|(left, _), (right, _)| {
                (left - target).abs().total_cmp(&(right - target).abs())
            })
            .expect("samples")
    };
    for start in [rise, fall] {
        let (time, voltage) = near(start + 0.5 * tsw);
        assert!(
            (time - (start + 0.5 * tsw)).abs() <= STEP,
            "no point near the midpoint"
        );
        assert!((voltage - expected(time)).abs() <= 1.0e-6);
    }
}

#[test]
fn an_n_device_holds_its_initial_state_until_its_net_changes() {
    // IS=1 holds the drive high while the net keeps its time-zero 0, so the
    // node reads high until the O device's net first changes at 2.8 ns, then
    // follows the net: it is already 1 there, so it stays high.
    let deck = RAMP_THROUGH_BOTH_DEVICES.replace(
        "N1 y 0 vdd DIN_T DGTLNET=d IO_T",
        "N1 y 0 vdd DIN_T DGTLNET=d IO_T IS=1",
    );
    let result = run(&deck, 20.0e-9, STEP);
    let high = 5.0 / (1.0 + 1.0e-5);
    let low = 5.0 / (1.0 + 1.0e5);
    let fall = transitions(&result, "d")[1].0;
    for (time, voltage) in voltages(&result, "y") {
        if time < fall {
            assert!(
                (voltage - high).abs() <= 1.0e-6,
                "V(y) at {time:e} is {voltage}, held high by IS=1"
            );
        } else if time >= fall + 1.0e-9 {
            assert!(
                (voltage - low).abs() <= 1.0e-6,
                "V(y) at {time:e} is {voltage}"
            );
        }
    }
}

#[test]
fn a_state_the_dinput_card_does_not_model_stops_the_run() {
    // The card models 0 alone; the net goes to 1 at 2.8 ns.
    let deck = RAMP_THROUGH_BOTH_DEVICES.replace(
        "S0RHI=1meg\n+ S1NAME=\"1\" S1TSW=1n S1RLO=1meg S1RHI=10)",
        "S0RHI=1meg)",
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let error = Engine::default()
        .run_tran(&netlist, 20.0e-9, STEP)
        .expect_err("PSpice stops on a state the card does not model");
    assert!(
        error
            .to_string()
            .contains("its digital net sent state 1 at"),
        "{error}"
    );
}
