//! A device that changes conduction inside a step is landed on, not stepped over.
//!
//! A diode with no junction or diffusion charge has no truncation term of its own, so before the
//! engine located its turn-off a DCM buck's freewheeling diode stopped conducting 108 ns into an
//! accepted 176 ns step: the trapezoid carried the inductor current on past zero, the switch node
//! then rang from point to point, and the output settled 0.8% high with the efficiency 2.3% high.
//! The reference is QSPICE with its step held to 0.25 ns, where its answer stops moving, averaged
//! over the last ten periods of a 3 ms run: 5.60004 V and 0.95501. RSpice with its own step held
//! to 1 ns gives 5.60002 V and 0.95504.
//!
//! An ideal switch is dated by its threshold truncation to a thousandth of its control's scale,
//! which on a hysteretic buck's slow feedback was most of a 10 ns step. Each cycle was timed by
//! where the grid put the last one's switching, so the converter's period moved with the step
//! ceiling and repeated only when the run fell into a lucky sequence of grid phases: at 9.5, 9.9,
//! 10 and 10.1 ns its cycles spread over 28, 59, 0 and 58 ns.

use rspice_core::engine::{Engine, SimulationConfig, TransientResult};
use rspice_core::netlist::Netlist;

const DCM_BUCK: &str = "\
* dcm buck: the inductor current falls to zero before each cycle ends
vin in 0 12
vg g 0 pulse(0 5 0 10n 10n 0.39u 2u)
s1 in sw g 0 swm
d1 0 sw dmod
l1 sw out 4.7u
c1 out 0 2u
rload out 0 50
.model swm sw(ron=0.01 roff=1meg vt=2.5)
.model dmod d(is=1e-9 rs=0.01)
.tran 0 3m steady
.end
";

/// The open switch's resistance, through which the inductor keeps a few microamps once the diode
/// is off.
const ROFF: f64 = 1e6;
/// The default relative tolerance the solver holds the run to.
const RELTOL: f64 = 1e-3;
const PERIOD: f64 = 2e-6;

fn voltage<'a>(result: &'a TransientResult, name: &str) -> &'a [f64] {
    let index = result
        .node_names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} present"));
    &result.voltages[index]
}

fn current<'a>(result: &'a TransientResult, name: &str) -> &'a [f64] {
    let index = result
        .branch_names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("branch {name} present in {:?}", result.branch_names));
    &result.branch_currents[index]
}

/// The mean of `values` over `[from, to]`, integrating the piecewise-linear waveform.
fn mean(time: &[f64], values: &[f64], (from, to): (f64, f64)) -> f64 {
    let mut total = 0.0;
    for k in 1..time.len() {
        let (a, b) = (time[k - 1], time[k]);
        let (lo, hi) = (a.max(from), b.min(to));
        if hi <= lo {
            continue;
        }
        let at = |t: f64| values[k - 1] + (values[k] - values[k - 1]) * (t - a) / (b - a);
        total += 0.5 * (at(lo) + at(hi)) * (hi - lo);
    }
    total / (to - from)
}

#[test]
fn a_dcm_buck_lands_on_its_diode_turning_off_and_matches_the_converged_answer() {
    let netlist = Netlist::parse(DCM_BUCK).expect("deck parses");
    // The default dialect's ceiling for `.tran 0 3m`: TSTOP / 1024.
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 3e-3, 3e-3 / 1024.0)
        .expect("transient solves");
    let report = result
        .energy
        .as_ref()
        .and_then(|ledger| ledger.report.as_ref())
        .expect("a steady run reports over its window");
    let window = report.window;
    let time = &result.time;
    let output = mean(time, voltage(&result, "out"), window);
    let efficiency = report.efficiency.expect("input and load are settled");
    assert!(
        (output / 5.6000 - 1.0).abs() < 1e-3,
        "V(out) {output} V against QSPICE's converged 5.6000 V"
    );
    assert!(
        (efficiency / 0.9550 - 1.0).abs() < 1e-3,
        "efficiency {efficiency} against QSPICE's converged 0.9550"
    );

    // The diode's current is the inductor's less the open switch's leakage.
    let (inductor, input, switch) = (
        current(&result, "l1"),
        voltage(&result, "in"),
        voltage(&result, "sw"),
    );
    let diode: Vec<f64> = (0..time.len())
        .map(|k| inductor[k] - (input[k] - switch[k]) / ROFF)
        .collect();
    let cycle = (window.1 - PERIOD, window.1);
    let points: Vec<usize> = (1..time.len())
        .filter(|&k| time[k - 1] >= cycle.0 && time[k] <= cycle.1)
        .collect();
    let peak = points
        .iter()
        .map(|&k| diode[k])
        .fold(f64::NEG_INFINITY, f64::max);
    let turn_off = points
        .iter()
        .copied()
        .find(|&k| diode[k - 1] > 0.0 && diode[k] <= 0.0 && diode[k - 1] < 0.5 * peak)
        .expect("the diode turns off inside the last cycle");
    // Located to the tolerance the solver holds the current to: the last point before the
    // turn-off carries no more than RELTOL of the cycle's peak, and the step across it is no longer
    // than RELTOL of the period.
    assert!(
        diode[turn_off - 1] <= RELTOL * peak,
        "{} A still conducting at {} s, against a {peak} A peak",
        diode[turn_off - 1],
        time[turn_off - 1]
    );
    let across = time[turn_off] - time[turn_off - 1];
    assert!(
        across <= RELTOL * PERIOD,
        "the step across the turn-off at {} s is {across} s",
        time[turn_off - 1]
    );
}

const HYSTERETIC_BUCK: &str = "\
* hysteretic buck: it clocks itself, so the switching node clocks the run
vin in 0 12
vref ref 0 5
s1 in sw ref fb swm
d1 0 sw dmod
l1 sw out 10u
c1 out x 10u
resr x 0 0.05
rload out 0 5
rf out fb 1
.model swm sw(ron=0.01 roff=1meg vt=0 vh=0.05)
.model dmod d(is=1e-9 rs=0.01)
.tran 0 300u uic
.end
";

/// The periods between the switching node's rising crossings of 6 V after `from`.
fn switching_periods(result: &TransientResult, from: f64) -> Vec<f64> {
    let (time, switch) = (&result.time, voltage(result, "sw"));
    let rises: Vec<f64> = (1..time.len())
        .filter(|&k| time[k - 1] >= from && switch[k - 1] < 6.0 && switch[k] >= 6.0)
        .map(|k| {
            let fraction = (6.0 - switch[k - 1]) / (switch[k] - switch[k - 1]);
            time[k - 1] + fraction * (time[k] - time[k - 1])
        })
        .collect();
    rises.windows(2).map(|pair| pair[1] - pair[0]).collect()
}

#[test]
fn a_self_clocked_buck_keeps_its_period_whatever_the_step_ceiling() {
    let netlist = Netlist::parse(HYSTERETIC_BUCK).expect("deck parses");
    let mut means = Vec::new();
    for ceiling in [9.5e-9, 9.9e-9, 10.1e-9] {
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 300e-6, ceiling)
            .expect("transient solves");
        // It settles within about 55 us.
        let periods = switching_periods(&result, 100e-6);
        assert!(
            periods.len() > 20,
            "{} cycles at {ceiling} s",
            periods.len()
        );
        let (shortest, longest) = periods
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &p| {
                (lo.min(p), hi.max(p))
            });
        let mean = periods.iter().sum::<f64>() / periods.len() as f64;
        assert!(
            longest - shortest <= RELTOL * mean,
            "at a {ceiling} s ceiling the cycles run from {shortest} s to {longest} s"
        );
        means.push(mean);
    }
    let (lowest, highest) = means
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &m| {
            (lo.min(m), hi.max(m))
        });
    assert!(
        highest - lowest <= RELTOL * highest,
        "the period moves with the ceiling: {means:?}"
    );
}
