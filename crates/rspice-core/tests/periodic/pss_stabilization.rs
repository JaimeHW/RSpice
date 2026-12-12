//! What a `.PSS` card's stabilization window decides, and what it does not.
//!
//! Stabilization only chooses where the shooting search starts: the orbit a
//! certified solve publishes is the same whether the circuit was settled for
//! ten periods first or for none. Spectre's `tstab` defaults to zero for the
//! same reason. Native shooting starts zero stabilization at the operating
//! point; event shooting always integrates two periods, because it chooses
//! the period's starting instant from the last one.

use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::{PssConfig, PssResult};
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

/// A half-wave rectifier into an RC load; RC = 10 ms against a 1 ms period,
/// so the output takes about a hundred periods to settle from rest.
const RECTIFIER: &str = "* half-wave rectifier\n\
                         V1 in 0 SIN(0 5 1k)\n\
                         D1 in out DMOD\n\
                         R1 out 0 1k\n\
                         C1 out 0 10u\n\
                         .model DMOD D(IS=1e-14)\n\
                         .end\n";

/// QSPICE's settled output over the last period of a 1.001 s transient
/// (100 RC), 0.2 us maximum step: `.tran 0 1.001 1 0.2u`.
const QSPICE_RECTIFIER_MIN: f64 = 3.906_249_944;
const QSPICE_RECTIFIER_MAX: f64 = 4.278_566_798;
const QSPICE_RECTIFIER_MEAN: f64 = 4.094_700_522;

/// A trailing-edge PWM buck in continuous conduction. The switch's
/// hysteresis sends it to event shooting.
const BUCK: &str = "* buck, continuous conduction\n\
                    Vin in 0 12.0\n\
                    Vramp ramp 0 PULSE(0 1 0 9.99u 10n 0 10u)\n\
                    Vc vc 0 0.45\n\
                    S1 in sw vc ramp swm\n\
                    D1 0 sw dfw\n\
                    L1 sw x 22u\n\
                    RL x out 20m\n\
                    C1 out y 22u\n\
                    RC y 0 20m\n\
                    Rload out 0 2.0\n\
                    Rsn sw z 100\n\
                    Csn z 0 1n\n\
                    .model swm SW(Ron=20m Roff=1Meg Vt=0 Vh=1m)\n\
                    .model dfw D(Is=1e-6 N=1.05 Rs=10m)\n\
                    .end\n";

/// A van der Pol oscillator at rest until a pulse kicks it at 10 us, which
/// is after the first period of about 6.3 us.
const OSCILLATOR: &str = "* van der Pol oscillator\n\
                          L1 osc 0 1u\n\
                          C1 osc 0 1u\n\
                          R1 osc 0 1k\n\
                          B1 osc 0 I=-0.051*v(osc)+0.025*v(osc)*v(osc)*v(osc)\n\
                          I1 0 osc PULSE(0 1 10u 10n 10n 1u 1)\n\
                          .end\n";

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
    let after = result.time.partition_point(|&sample| sample < time);
    if after == 0 {
        return values[0];
    }
    if after == result.time.len() {
        return values[after - 1];
    }
    let (t0, t1) = (result.time[after - 1], result.time[after]);
    values[after - 1] + (values[after] - values[after - 1]) * (time - t0) / (t1 - t0)
}

/// The largest gap between two orbits of `node`, at every sample of `a`.
fn widest_gap(a: &PssResult, b: &PssResult, node: &str) -> f64 {
    a.time
        .iter()
        .zip(trace(a, node))
        .map(|(&time, &value)| (value - at(b, node, time)).abs())
        .fold(0.0, f64::max)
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

#[test]
fn native_shooting_with_no_stabilization_publishes_the_settled_orbit() {
    let rested = orbit(
        RECTIFIER,
        PssConfig::new(1.0e3)
            .with_max_iterations(2)
            .with_tstab_periods(0),
    );
    let settled = orbit(
        RECTIFIER,
        PssConfig::new(1.0e3)
            .with_max_iterations(2)
            .with_tstab_periods(10),
    );
    let gap = widest_gap(&rested, &settled, "out");
    assert!(gap <= 1.0e-9, "zero and ten periods part by {gap:e} V");

    let output = trace(&rested, "out");
    let low = output.iter().copied().fold(f64::INFINITY, f64::min);
    let high = output.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    for (what, ours, qspice) in [
        ("minimum", low, QSPICE_RECTIFIER_MIN),
        ("maximum", high, QSPICE_RECTIFIER_MAX),
        ("mean", mean(&rested, "out"), QSPICE_RECTIFIER_MEAN),
    ] {
        assert!(
            (ours - qspice).abs() <= 2.0e-5,
            "the output's {what} is {ours} V against QSPICE's {qspice} V"
        );
    }
}

#[test]
fn event_shooting_with_no_stabilization_settles_two_periods_first() {
    let config = || PssConfig::new(100.0e3);
    let rested = orbit(BUCK, config().with_tstab_periods(0));
    let two = orbit(BUCK, config().with_tstab_periods(2));
    let twenty = orbit(BUCK, config().with_tstab_periods(20));

    assert_eq!(
        trace(&rested, "out"),
        trace(&two, "out"),
        "zero stabilization periods are event shooting's two"
    );
    // The orbit's time steps start from the points its stabilization took, so
    // the two are solved on steps of their own and agree to what those leave,
    // a thousandth of the RELTOL they are certified within.
    let gap = widest_gap(&rested, &twenty, "out");
    assert!(gap <= 5.0e-6, "zero and twenty periods part by {gap:e} V");
    let (ours, settled) = (mean(&rested, "out"), mean(&twenty, "out"));
    assert!(
        (ours - settled).abs() <= 1.0e-6,
        "the mean output is {ours} V with no stabilization and {settled} V with twenty periods"
    );
}

/// An oscillator searched for before it has started rests at its operating
/// point, which repeats after any period; the solve used to publish that
/// flat line, at the guessed period, as the oscillation.
#[test]
fn an_oscillator_that_has_not_started_is_refused_rather_than_published_flat() {
    let netlist = Netlist::parse(OSCILLATOR).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    for periods in [0, 1] {
        let error = engine
            .run_pss_with_abort(
                &netlist,
                PssConfig::autonomous()
                    .with_period_guess(6.3e-6)
                    .with_tstab_periods(periods),
                &NoAbort,
            )
            .expect_err("an oscillator at rest has no periodic steady state")
            .to_string();
        assert!(
            error.contains("PSS found no oscillation"),
            "{periods} stabilization periods: {error}"
        );
    }
}
