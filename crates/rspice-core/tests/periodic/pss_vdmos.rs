//! Native VDMOS power devices in periodic steady state and the periodic
//! small-signal analyses around it.
use rspice_core::analysis::{PssConfig, PssResult};
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::{Netlist, NoAbort};

fn orbit(deck: &str, config: PssConfig) -> PssResult {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    Engine::new(SimulationConfig::default())
        .run_pss_with_abort(&netlist, config, &NoAbort)
        .unwrap_or_else(|error| panic!("PSS solves: {error}"))
        .result
}

fn trace<'a>(result: &'a PssResult, node: &str) -> &'a [f64] {
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("{node} is in {:?}", result.node_names));
    &result.waveforms[index].values
}

/// The orbit's value at `time`, read linearly between its samples.
fn at(result: &PssResult, node: &str, time: f64) -> f64 {
    let values = trace(result, node);
    let after = result
        .time
        .partition_point(|&sample| sample < time)
        .clamp(1, result.time.len() - 1);
    let (t0, t1) = (result.time[after - 1], result.time[after]);
    values[after - 1] + (values[after] - values[after - 1]) * (time - t0) / (t1 - t0)
}

/// The mean over the period, by the trapezoid rule on the orbit's samples.
fn mean(result: &PssResult, node: &str) -> f64 {
    let values = trace(result, node);
    let area: f64 = result
        .time
        .windows(2)
        .zip(values.windows(2))
        .map(|(time, value)| (time[1] - time[0]) * (value[0] + value[1]) / 2.0)
        .sum();
    area / (result.time[result.time.len() - 1] - result.time[0])
}

/// A switch charges a VDMOS's drain through 1 kΩ for half of each 1 µs
/// period; the device, on at 3 V, pulls it down. The switch sends it to
/// event shooting.
const SWITCHED_LOAD: &str = "switched vdmos load\n\
    Vlo lo 0 PULSE(0 1 0 10n 10n 490n 1u)\n\
    Vin in 0 DC 5\n\
    S1 in a lo 0 swm\n\
    R1 a out 1k\n\
    C1 out 0 100p\n\
    Vg g 0 DC 3\n\
    M1 out g 0 0 vd\n\
    .model vd VDMOS(Vto=2 Kp=0.1)\n\
    .model swm SW(Ron=1 Roff=1Meg Vt=0.5 Vh=0.01)\n\
    .end\n";

/// QSPICE's last period of `.tran 0 60u` at a 0.5 ns maximum step: the
/// output's mean and its value 0.1, 0.4 and 0.75 µs into the period.
const QSPICE_SWITCHED_LOAD_MEAN: f64 = 0.025_386_1;
const QSPICE_SWITCHED_LOAD_AT: [(f64, f64); 3] = [
    (0.1e-6, 0.050_730_0),
    (0.4e-6, 0.050_730_0),
    (0.75e-6, 4.995_08e-5),
];

#[test]
fn event_shooting_settles_a_switched_vdmos_load_where_qspice_does() {
    let result = orbit(SWITCHED_LOAD, PssConfig::new(1.0e6));
    let ours = mean(&result, "out");
    assert!(
        (ours - QSPICE_SWITCHED_LOAD_MEAN).abs() <= 5.0e-4 * QSPICE_SWITCHED_LOAD_MEAN,
        "the mean output is {ours} V against QSPICE's {QSPICE_SWITCHED_LOAD_MEAN} V"
    );
    for (time, qspice) in QSPICE_SWITCHED_LOAD_AT {
        let ours = at(&result, "out", time);
        assert!(
            (ours - qspice).abs() <= 5.0e-4 * QSPICE_SWITCHED_LOAD_AT[0].1,
            "at {time} s the output is {ours} V against QSPICE's {qspice} V"
        );
    }
}
