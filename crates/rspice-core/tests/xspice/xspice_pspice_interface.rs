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
use rspice_core::notice::{EngineNotice, NoticeCollector};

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

//=============================================================================
// Interfaces at analog nodes
//=============================================================================

/// The step the interface tests resolve their edges to.
const FINE: f64 = 5e-12;

fn voltage_at(result: &TransientResult, node: &str, time: f64) -> f64 {
    let points = voltages(result, node);
    let after = points
        .iter()
        .position(|(t, _)| *t >= time)
        .unwrap_or_else(|| panic!("{node} ends before {time:e}"));
    if after == 0 {
        return points[0].1;
    }
    let ((t0, v0), (t1, v1)) = (points[after - 1], points[after]);
    v0 + (v1 - v0) * (time - t0) / (t1 - t0)
}

fn assert_close(label: &str, got: f64, expected: f64, tolerance: f64) {
    assert!(
        (got - expected).abs() <= tolerance,
        "{label}: {got} V, expected {expected} V within {tolerance} V"
    );
}

/// When the net first goes to the state `token` names, at any strength.
fn first_transition_to(result: &TransientResult, node: &str, token: &str) -> f64 {
    let transitions = transitions(result, node);
    transitions
        .iter()
        .find(|(_, value)| value.starts_with(token))
        .map(|(time, _)| *time)
        .unwrap_or_else(|| panic!("{node} never goes to {token}: {transitions:?}"))
}

/// An edge an interface reads at the first step after `expected`.
fn assert_edge(label: &str, got: f64, expected: f64) {
    assert!(
        got >= expected - 1e-13 && got <= expected + 2.0 * FINE,
        "{label} at {got:e} s, expected at {expected:e} s, at most two steps late"
    );
}

const INVERTER_CARDS: &str = "\
.model D0_GATE UGATE (TPLHTY=5n TPHLTY=5n)
.model IO_STD UIO (DRVH=96.4 DRVL=104)
";

/// The middle node's share of a 5 V drive through 1 ohm against 1 Gohm,
/// loaded by 10 kohm and an O device's 1 Tohm.
const MID_HIGH: f64 = 4.999_500_044_991_000_5;

/// PSpice gives each U pin an interface at its own device's supply: U1's
/// output drives `mid` between ground and 5 V, and U2's input reads it
/// against half of 3.3 V. The default per-pin DtoA's resistances move
/// geometrically over 1 ns from 1 Gohm/1 ohm to 1 ohm/1 Gohm, so loaded by
/// 10 kohm the node falls through 1.65 V 0.4709 ns into the switch; at 2.5 V,
/// half U1's supply, it would be 0.4402 ns.
#[test]
fn u_devices_at_different_supplies_on_one_net_each_convert_at_their_own() {
    let deck = format!(
        "* Two U inverters with different supplies on one analog net\n\
         VDD vdd 0 5\n\
         VCC vcc 0 3.3\n\
         VIN in 0 PULSE(0 5 10n 1n 1n 50n 100n)\n\
         U1 INV vdd 0 in mid D0_GATE IO_STD\n\
         U2 INV vcc 0 mid out D0_GATE IO_STD\n\
         Rm mid 0 10k\n\
         RL out 0 10k\n\
         {INVERTER_CARDS}.end\n"
    );
    let result = run(&deck, 40e-9, FINE);
    assert_close(
        "V(mid) high",
        voltage_at(&result, "mid", 5e-9),
        MID_HIGH,
        1e-6,
    );
    assert_close(
        "V(mid) low",
        voltage_at(&result, "mid", 40e-9),
        MID_HIGH * 1e-9,
        1e-6,
    );
    assert_close("V(out) low", voltage_at(&result, "out", 5e-9), 0.0, 1e-6);
    assert_close("V(out) high", voltage_at(&result, "out", 40e-9), 3.3, 1e-6);

    // U1's input converts through the net's adc_bridge, 1 ns late.
    let driven = first_transition_to(&result, "MID$DTOA", "0");
    assert_edge("U1's output", driven, 16.5e-9);
    let read = first_transition_to(&result, "MID$ATOD", "0");
    assert_edge("U2's input", read - driven, 0.470_915e-9);
    let out = first_transition_to(&result, "OUT", "1");
    assert!(
        (out - read - 5e-9).abs() < 1e-13,
        "U2 switches 5 ns after its input: {out:e}"
    );
}

/// A device whose DGND a rail holds at 1 V reads its input 2 V above it,
/// half of 5 V less 1 V, and drives its output between 1 V and 5 V.
#[test]
fn a_u_device_whose_dgnd_is_held_off_ground_converts_against_it() {
    let deck = format!(
        "* A U inverter whose DGND is held at 1 V\n\
         VDD vdd 0 5\n\
         VG vg 0 1\n\
         VIN in 0 PULSE(0 5 10n 1n 1n 50n 100n)\n\
         U1 INV vdd vg in out D0_GATE IO_STD\n\
         RL out 0 10k\n\
         {INVERTER_CARDS}.end\n"
    );
    let result = run(&deck, 40e-9, FINE);
    let share = 1.0 / (1.0 + 1e-9 + 1e-4 + 1e-12);
    assert_close(
        "V(out) high",
        voltage_at(&result, "out", 5e-9),
        (5.0 + 1e-9) * share,
        1e-6,
    );
    assert_close(
        "V(out) low",
        voltage_at(&result, "out", 40e-9),
        (5e-9 + 1.0) * share,
        1e-6,
    );
    let read = first_transition_to(&result, "IN$ATOD", "1");
    assert_edge("U1's input", read, 10.6e-9);
    let driven = first_transition_to(&result, "OUT$DTOA", "0");
    assert!(
        (driven - read - 5e-9).abs() < 1e-13,
        "U1 switches 5 ns after its input: {driven:e}"
    );
}

/// PSpice calls `DIGIFPWR` for the interfaces, which holds `$G_DPWR` at 5 V:
/// a divider hung from it reads half.
#[test]
fn digifpwr_holds_an_undriven_global_supply_an_analog_element_uses() {
    let deck = format!(
        "* An analog divider on the undriven $G_DPWR\n\
         VIN in 0 PULSE(0 5 10n 1n 1n 50n 100n)\n\
         U1 INV $G_DPWR $G_DGND in out D0_GATE IO_STD\n\
         RL out 0 10k\n\
         RP pu $G_DPWR 10k\n\
         RD pu 0 10k\n\
         {INVERTER_CARDS}.end\n"
    );
    let result = run(&deck, 40e-9, 0.5e-9);
    for time in [5e-9, 40e-9] {
        assert_close(
            "V($G_DPWR)",
            voltage_at(&result, "$G_DPWR", time),
            5.0,
            1e-9,
        );
        assert_close("V(pu)", voltage_at(&result, "pu", time), 2.5, 1e-9);
    }
    assert_close("V(out) high", voltage_at(&result, "out", 5e-9), 5.0, 1e-6);
}

/// Where the deck defines the interface subcircuits and the power supply an
/// I/O model names, PSpice calls them, passing the model's DRVH: here the
/// DtoA loads its node with 1 kohm per ohm of DRVH, and the supply holds
/// `$G_DPWR` at 3.3 V. The AtoD's O device reads the ramp up through 1.4 V
/// and down through 1.2 V.
#[test]
fn a_deck_that_defines_its_interfaces_and_supply_converts_through_them() {
    let deck = "\
* PSpice interfaces the deck defines
VIN in 0 PWL(0 0 10n 5 20n 0)
U1 INV $G_DPWR $G_DGND in out D0_GATE IO_T
RL out 0 10k
.model D0_GATE UGATE (TPLHTY=5n TPHLTY=5n)
.model IO_T UIO (ATOD1=\"ATOD_T\" DTOA1=\"DTOA_T\" DIGPOWER=\"PWR_T\" DRVH=10 DRVL=20)
.subckt ATOD_T A D DPWR DGND PARAMS: CAPACITANCE=0
O0 A DGND DO_T DGTLNET=D IO_T
.ends
.subckt DTOA_T D A DPWR DGND PARAMS: DRVL=0 DRVH=0 CAPACITANCE=0
N0 A DGND DPWR DIN_T DGTLNET=D IO_T
RD A DGND {1k*DRVH}
.ends
.subckt PWR_T AGND OPTIONAL: DPWR=$G_DPWR DGND=$G_DGND PARAMS: VOLTAGE=3.3
VDPWR DPWR DGND {VOLTAGE}
VDGND DGND AGND 0
.ends
.model DO_T DOUTPUT(S0NAME=\"0\" S0VLO=-1 S0VHI=1.4 S1NAME=\"1\" S1VLO=1.2 S1VHI=6)
.model DIN_T DINPUT(S0NAME=\"0\" S0TSW=1n S0RLO=10 S0RHI=1meg
+ S1NAME=\"1\" S1TSW=1n S1RLO=1meg S1RHI=10)
.end
";
    let collector = NoticeCollector::new();
    let _installed = collector.install();
    let result = run(deck, 30e-9, FINE);
    // 3.3 V through 10 ohm, against 1 Mohm, 10 kohm and DRVH's 10 kohm.
    let high = 3.3 * 0.1 / (0.1 + 1e-6 + 2e-4);
    assert_close(
        "V($G_DPWR)",
        voltage_at(&result, "$G_DPWR", 5e-9),
        3.3,
        1e-9,
    );
    assert_close("V(out) high", voltage_at(&result, "out", 5e-9), high, 1e-6);
    assert_close(
        "V(out) low",
        voltage_at(&result, "out", 12e-9),
        high * 1e-5,
        1e-6,
    );
    assert_edge(
        "the rising read",
        first_transition_to(&result, "IN$ATOD", "1"),
        2.8e-9,
    );
    assert_edge(
        "the falling read",
        first_transition_to(&result, "IN$ATOD", "0"),
        17.6e-9,
    );
    assert_eq!(
        transitions(&result, "OUT$DTOA")
            .iter()
            .map(|(_, value)| value.as_str())
            .collect::<Vec<_>>(),
        ["0s", "1s"]
    );
    let defaulted: Vec<_> = collector
        .take()
        .into_iter()
        .filter(|recorded| matches!(recorded.notice, EngineNotice::DefaultInterfaces { .. }))
        .collect();
    assert!(defaulted.is_empty(), "{defaulted:#?}");
}

/// A device whose I/O model or interfaces the deck does not define converts
/// through RSpice's default converters, and the run says so once, naming
/// what is missing.
#[test]
fn u_devices_without_their_interfaces_say_so_once() {
    let deck = format!(
        "* PSpice U-devices whose interfaces the deck does not define\n\
         VIN in 0 PULSE(0 5 10n 1n 1n 50n 100n)\n\
         U1 INV $G_DPWR $G_DGND in o1 D0_GATE IO_STD\n\
         U2 INV $G_DPWR $G_DGND in o2 D0_GATE\n\
         U3 INV $G_DPWR $G_DGND in o3 D0_GATE IO_X\n\
         R1 o1 0 10k\n\
         R2 o2 0 10k\n\
         R3 o3 0 10k\n\
         {INVERTER_CARDS}.end\n"
    );
    let collector = NoticeCollector::new();
    let _installed = collector.install();
    let result = run(&deck, 40e-9, 0.5e-9);
    for node in ["o1", "o2", "o3"] {
        assert_close(node, voltage_at(&result, node, 5e-9), 5.0, 1e-6);
    }
    let defaulted: Vec<_> = collector
        .take()
        .into_iter()
        .filter_map(|recorded| match recorded.notice {
            EngineNotice::DefaultInterfaces {
                devices,
                missing,
                unnamed,
            } => Some((devices, missing, unnamed)),
            _ => None,
        })
        .collect();
    let owned = |names: &[&str]| {
        names
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        defaulted,
        [(
            owned(&["U1", "U2", "U3"]),
            owned(&["AtoDDefault", "DtoADefault", "IO_X"]),
            owned(&["U2"]),
        )]
    );
}

/// Two tri-state buffers share a bus that 10 kohm pulls toward 2 V. PSpice
/// gives each output a DtoA of its own, and a DtoA at Z drives through
/// neither rail, so with both released the pull wins: 2 V, less what the
/// four 1 Gohm legs take. Enabled in turn, U1 drives a 1 high and U2 a 0
/// low through 1 ohm. (Converting the bus once, an ideal source would hold
/// it at half the supply while both are released.)
#[test]
fn tri_state_outputs_on_one_bus_let_go_of_it_at_z() {
    let deck = "\
* Two tri-state U drivers on one analog bus
VA a 0 5
VB b 0 0
VE1 e1 0 PWL(0 0 10n 0 10.1n 5 30n 5 30.1n 0)
VE2 e2 0 PWL(0 0 40n 0 40.1n 5 60n 5 60.1n 0)
U1 BUF3 $G_DPWR $G_DGND a e1 bus DLY IO_STD
U2 BUF3 $G_DPWR $G_DGND b e2 bus DLY IO_STD
RL bus vp 10k
VP vp 0 2
.model DLY UTGATE (TPLHTY=2n TPHLTY=2n TPZHTY=2n TPZLTY=2n TPHZTY=2n TPLZTY=2n)
.model IO_STD UIO (DRVH=96.4 DRVL=104)
.end
";
    let result = run(deck, 80e-9, 0.1e-9);
    let released = (2.0 * 1e-4 + 5.0 * 2e-9) / (1e-4 + 4e-9);
    let one = (5.0 + 5e-9 + 2.0 * 1e-4) / (1.0 + 3e-9 + 1e-4);
    let zero = (1e-8 + 2.0 * 1e-4) / (1.0 + 3e-9 + 1e-4);
    for (time, expected, label) in [
        (5e-9, released, "both released"),
        (20e-9, one, "U1 drives 1"),
        (37e-9, released, "both released again"),
        (50e-9, zero, "U2 drives 0"),
        (75e-9, released, "both released at the end"),
    ] {
        assert_close(label, voltage_at(&result, "bus", time), expected, 1e-6);
    }
}

/// A digital net's U-devices and the timing and I/O models the delay tests
/// share: an inverter rising in 5 ns and falling in 4 ns, its I/O model
/// loading each input with 5 pF and each output with 10 pF, driving through
/// 100 ohm high and 50 ohm low.
const LOADED_CARDS: &str = "\
.model D_INV UGATE (TPLHTY=5n TPHLTY=4n)
.model IO_L UIO (INLD=5p OUTLD=10p DRVH=100 DRVL=50)
.model IO_STM UIO (DRVH=50 DRVL=50)
";

/// The first time after `after` that the digital net `node` takes `token`.
fn event_after(result: &TransientResult, node: &str, token: &str, after: f64) -> f64 {
    let transitions = transitions(result, node);
    transitions
        .iter()
        .find(|(time, value)| *time > after && value.starts_with(token))
        .map(|(time, _)| *time)
        .unwrap_or_else(|| panic!("{node} never goes to {token} after {after:e}: {transitions:?}"))
}

fn assert_at(label: &str, got: f64, expected: f64) {
    assert!(
        (got - expected).abs() <= 1e-18,
        "{label} at {got:e} s, expected at {expected:e} s"
    );
}

/// An output driving a digital net is slower by DRVH (rising) or DRVL
/// (falling) times the net's total load times ln 2. U1 drives `y`, read by
/// U2 and U3: 10 pF of its own and 5 pF of each reader's, 20 pF. U2 drives
/// `z1`, which nothing reads: its own 10 pF. The stimulus has no delay to
/// load.
#[test]
fn a_u_output_on_a_digital_net_takes_its_loading_delay() {
    let deck = format!(
        "* PSpice loading delay on digital nets\n\
         U0 STIM(1,1) $G_DPWR $G_DGND a IO_STM\n\
         + 0s 0\n\
         + 5ns 1\n\
         + 25ns 0\n\
         U1 INV $G_DPWR $G_DGND a y D_INV IO_L\n\
         U2 INV $G_DPWR $G_DGND y z1 D_INV IO_L\n\
         U3 INV $G_DPWR $G_DGND y z2 D_INV IO_L\n\
         {LOADED_CARDS}.end\n"
    );
    let result = run(&deck, 50e-9, 1e-9);
    let ln2 = std::f64::consts::LN_2;
    let y_fall = 5e-9 + 4e-9 + 50.0 * 20e-12 * ln2;
    let y_rise = 25e-9 + 5e-9 + 100.0 * 20e-12 * ln2;
    assert_at("y falls", event_after(&result, "y", "0", 5e-9), y_fall);
    assert_at("y rises", event_after(&result, "y", "1", 25e-9), y_rise);
    assert_at(
        "z1 rises",
        event_after(&result, "z1", "1", y_fall),
        y_fall + 5e-9 + 100.0 * 10e-12 * ln2,
    );
    assert_at(
        "z1 falls",
        event_after(&result, "z1", "0", y_rise),
        y_rise + 4e-9 + 50.0 * 10e-12 * ln2,
    );
}

/// A delay of zero takes no loading delay: U1's rising delay is zero, which
/// the gate runs as its 1 ps floor, while its falling delay takes the load.
#[test]
fn a_zero_delay_takes_no_loading_delay() {
    let deck = "\
* PSpice zero delay on a loaded net
U0 STIM(1,1) $G_DPWR $G_DGND a IO_STM
+ 0s 0
+ 5ns 1
+ 25ns 0
U1 INV $G_DPWR $G_DGND a y D_ZERO IO_L
U2 INV $G_DPWR $G_DGND y z D_ZERO IO_L
.model D_ZERO UGATE (TPLHTY=0 TPHLTY=4n)
.model IO_L UIO (INLD=5p OUTLD=10p DRVH=100 DRVL=50)
.model IO_STM UIO (DRVH=50 DRVL=50)
.end
";
    let result = run(deck, 50e-9, 1e-9);
    let ln2 = std::f64::consts::LN_2;
    assert_at(
        "y falls",
        event_after(&result, "y", "0", 5e-9),
        9e-9 + 50.0 * 15e-12 * ln2,
    );
    assert_at(
        "y rises",
        event_after(&result, "y", "1", 25e-9),
        25e-9 + 1e-12,
    );
}

/// An output driving an interface the deck defines is faster by its I/O
/// model's switching time at its DtoA level: U1's falling 4 ns less TSWHL1's
/// 1 ns, its rising 5 ns less TSWLH1's 2 ns. U2's delays are shorter than the
/// switching times, which leaves them zero, run as the gate's 1 ps floor.
#[test]
fn an_output_at_the_decks_interface_is_faster_by_its_switching_time() {
    let deck = "\
* PSpice switching times at the deck's interfaces
U0 STIM(1,1) $G_DPWR $G_DGND a IO_STM
+ 0s 0
+ 5ns 1
+ 25ns 0
U1 INV $G_DPWR $G_DGND a out D_INV IO_T
U2 INV $G_DPWR $G_DGND a fast D_FAST IO_T
RL out 0 10k
RF fast 0 10k
.model D_INV UGATE (TPLHTY=5n TPHLTY=4n)
.model D_FAST UGATE (TPLHTY=1n TPHLTY=0.5n)
.model IO_T UIO (DTOA1=\"DTOA_T\" DIGPOWER=\"PWR_T\" DRVH=10 DRVL=20 TSWLH1=2n TSWHL1=1n)
.model IO_STM UIO (DRVH=50 DRVL=50)
.subckt DTOA_T D A DPWR DGND PARAMS: DRVL=0 DRVH=0 CAPACITANCE=0
N0 A DGND DPWR DIN_T DGTLNET=D IO_T
.ends
.subckt PWR_T AGND OPTIONAL: DPWR=$G_DPWR DGND=$G_DGND PARAMS: VOLTAGE=5
VDPWR DPWR DGND {VOLTAGE}
VDGND DGND AGND 0
.ends
.model DIN_T DINPUT(S0NAME=\"0\" S0TSW=1n S0RLO=10 S0RHI=1meg
+ S1NAME=\"1\" S1TSW=1n S1RLO=1meg S1RHI=10)
.end
";
    let result = run(deck, 50e-9, 1e-9);
    assert_at(
        "OUT$DTOA falls",
        event_after(&result, "OUT$DTOA", "0", 5e-9),
        8e-9,
    );
    assert_at(
        "OUT$DTOA rises",
        event_after(&result, "OUT$DTOA", "1", 25e-9),
        28e-9,
    );
    assert_at(
        "FAST$DTOA falls",
        event_after(&result, "FAST$DTOA", "0", 5e-9),
        5e-9 + 1e-12,
    );
    assert_at(
        "FAST$DTOA rises",
        event_after(&result, "FAST$DTOA", "1", 25e-9),
        25e-9 + 1e-12,
    );
}

/// A flip-flop adds its rising and falling delays to whichever output rises
/// or falls, so where Q and QBAR carry different loads it runs as one copy
/// per output. Q is read by two inverters, 20 pF; QBAR by one, 15 pF. The
/// clock rises at 10 ns with D high; the lowering's clock delay is 6 ns and
/// its rising and falling delays 1 ns.
#[test]
fn a_flip_flop_whose_outputs_carry_different_loads_delays_each_by_its_own() {
    let deck = "\
* PSpice flip-flop outputs with different loads
U0 STIM(1,1) $G_DPWR $G_DGND clk IO_STM
+ 0s 0
+ 10ns 1
U9 STIM(1,1) $G_DPWR $G_DGND d IO_STM
+ 0s 1
U1 DFF(1) $G_DPWR $G_DGND $D_HI $D_HI clk d q qb D_DFF IO_L
U2 INV $G_DPWR $G_DGND q r1 D_INV IO_L
U3 INV $G_DPWR $G_DGND q r2 D_INV IO_L
U4 INV $G_DPWR $G_DGND qb r3 D_INV IO_L
.model D_DFF UEFF (TPCLKQLHTY=6n TPCLKQHLTY=6n)
.model D_INV UGATE (TPLHTY=5n TPHLTY=4n)
.model IO_L UIO (INLD=5p OUTLD=10p DRVH=100 DRVL=50)
.model IO_STM UIO (DRVH=50 DRVL=50)
.end
";
    let result = run(deck, 40e-9, 1e-9);
    let ln2 = std::f64::consts::LN_2;
    assert_at(
        "q rises",
        event_after(&result, "q", "1", 10e-9),
        17e-9 + 100.0 * 20e-12 * ln2,
    );
    assert_at(
        "qb falls",
        event_after(&result, "qb", "0", 10e-9),
        17e-9 + 50.0 * 15e-12 * ln2,
    );
}

/// A clock through a buffer and an inverter in a subcircuit, one supply that
/// is analog, and the output card `print`.
fn printed_deck(print: &str) -> String {
    format!(
        "\
* PSpice digital output variables
X1 clk o cell
.SUBCKT cell c y
UB BUF $G_DPWR $G_DGND c m D_GATE IO_L
UI INV $G_DPWR $G_DGND m y D_GATE IO_L
.ENDS
UC STIM(1,1) $G_DPWR $G_DGND clk IO_L
+ 0s 0
+ 10ns 1
+ 20ns X
+ 30ns 0
VA a 0 2
RA a 0 1k
.model D_GATE UGATE (TPLHTY=3n TPHLTY=2n)
.model IO_L UIO
{print}
.tran 1n 40n
.end
"
    )
}

/// What `print` fails with, reading the deck or starting its run.
fn printed_refusal(print: &str) -> String {
    match Netlist::parse(&printed_deck(print)) {
        Err(error) => error.to_string(),
        Ok(netlist) => Engine::default()
            .run_tran(&netlist, 40.0e-9, 1.0e-9)
            .err()
            .unwrap_or_else(|| panic!("{print} should be refused"))
            .to_string(),
    }
}

/// `D(node)` is the node's level at each row, 0, 1 or 0.5 for X, by any name
/// the deck gives it. `D(*)` is every digital node and `D(alias(*))` those
/// outside a subcircuit.
#[test]
fn an_output_card_prints_digital_nodes() {
    let netlist = Netlist::parse(&printed_deck(
        ".print tran D(clk) D(X1.y) D(X1:m) {2*D(clk)+V(a)} D(*) D(alias(*))\n\
         .print/dgtlchg tran clk D(o)",
    ))
    .expect("the deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 40.0e-9, 1.0e-9)
        .expect("the transient solves");
    let columns = rspice_core::analysis::evaluate_tran_output_requests_with_abort(
        &netlist,
        &result,
        Default::default(),
        &rspice_core::NoAbort,
    )
    .expect("the columns evaluate");

    let level = |node: &str| {
        let points = result.digital_trace_named(node).expect("a digital trace");
        let at = |time: f64| {
            let point = points.iter().rfind(|point| point.time <= time + 1.0e-18);
            match point.and_then(|point| point.value.to_bool()) {
                Some(level) => f64::from(u8::from(level)),
                None => 0.5,
            }
        };
        result.time.iter().map(|&time| at(time)).collect::<Vec<_>>()
    };
    let clock = level("clk");
    for state in [0.0, 0.5, 1.0] {
        assert!(
            clock.contains(&state),
            "the clock is at {state} for a while"
        );
    }
    let traces = result.digital_traces.iter().map(|trace| &*trace.node_name);
    let outside = traces.clone().filter(|name| !name.contains('.'));
    let mut expected = vec![
        ("D(clk)".to_string(), "digital", clock.clone()),
        ("D(X1.y)".to_string(), "digital", level("o")),
        ("D(X1:m)".to_string(), "digital", level("x1.m")),
    ];
    let sum = clock.iter().map(|level| 2.0 * level + 2.0).collect();
    expected.push(("{2*D(clk)+V(a)}".to_string(), "parameter", sum));
    for name in traces.chain(outside).chain(["clk", "o"]) {
        expected.push((format!("D({name})"), "digital", level(name)));
    }
    assert_eq!(
        columns.iter().map(|(name, ..)| name).collect::<Vec<_>>(),
        expected.iter().map(|(name, ..)| name).collect::<Vec<_>>()
    );
    for (column, expected) in columns.iter().zip(&expected) {
        assert_eq!(column, expected);
    }
}

#[test]
fn a_digital_output_variable_names_a_digital_node_of_a_transient() {
    for (print, says) in [
        (".print tran D(a)", "V(a)"),
        (".print tran D(nowhere)", "nowhere"),
        (".print ac D(clk)", "transient"),
        (".print tran D(clk,o)", "one digital node"),
        (".print tran {2*D(*)}", "stand alone"),
        (".print/dgtlchg tran V(a)", "digital nodes only"),
        (".print/dgtlchg dc clk", "transient"),
        (".print tran V(clk)", "D(CLK)"),
        (".esave o\n.print tran D(clk)", ".ESAVE"),
    ] {
        let refusal = printed_refusal(print);
        assert!(refusal.contains(says), "{print}: {refusal}");
    }
}
