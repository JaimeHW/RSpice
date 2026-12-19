//! A `.TRAN` maximum step longer than the run limits no step, so it must not
//! change what the run resolves.

use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect, TransientResult};
use rspice_core::execution::resolve_dialect_transient_maximum_step;
use rspice_core::netlist::Netlist;

const DIALECTS: [SpiceDialect; 3] = [
    SpiceDialect::BestAvailable,
    SpiceDialect::Ngspice,
    SpiceDialect::Xyce,
];
const RISE: f64 = 1.0e-9;
const TSTOP: f64 = 2.0e-3;

/// An RC (1 ms) behind a PULSE with a 1 ns rise, over a 2 ms run.
fn run(dialect: SpiceDialect, authored: f64, max_step: f64) -> TransientResult {
    let deck = format!(
        "* RC step with a 1 ns rise\n\
         v1 1 0 pulse(0 1 0 1n 1n 10m 20m)\n\
         r1 1 2 1k\n\
         c1 2 0 1u\n\
         .tran 250u 2m 0 {authored}\n\
         .end\n"
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
        .run_tran(&netlist, TSTOP, max_step)
        .expect("transient solves")
}

fn assert_edge_and_end(result: &TransientResult, case: &str) {
    assert!(
        result.time.contains(&RISE),
        "{case}: no accepted point on the edge at 1 ns in {:?}",
        &result.time[..result.time.len().min(8)]
    );
    assert_eq!(result.time.last().copied(), Some(TSTOP), "{case}");
}

/// Ceilings of 10 us, 10 s and 1e10 s, resolved from the card as a run
/// resolves them. Integrating the ramp for r = 1 ns and charging to t = 2 ms
/// gives `1 - (RC/r)(1 - exp(-r/RC)) exp(-(t - r)/RC)`. Taken as written, the
/// minimum step and the breakpoint merge window scaled from the ceiling, so
/// the 10 s ceiling merged the edge at 1 ns into t=0 and the 1e10 s one
/// merged every edge, ending in one 2 ms backward-Euler step at 0.667 V.
/// QSPICE prints the same 0.8646643 V under all three ceilings, and Xyce
/// keeps the edge under both long ones.
#[test]
fn a_ceiling_longer_than_the_run_keeps_the_pulse_edge() {
    let rc: f64 = 1.0e-3;
    let expected = 1.0 - (rc / RISE) * (1.0 - (-RISE / rc).exp()) * (-(TSTOP - RISE) / rc).exp();
    for dialect in DIALECTS {
        for authored in [10.0e-6, 10.0, 1.0e10] {
            let max_step = resolve_dialect_transient_maximum_step(
                dialect,
                250e-6,
                TSTOP,
                None,
                Some(authored),
            )
            .expect("ceiling resolves");
            let result = run(dialect, authored, max_step);
            let case = format!("{dialect:?}, TMAX={authored:e}");
            assert_edge_and_end(&result, &case);
            let out = *result
                .try_voltage_waveform_named("2")
                .unwrap()
                .last()
                .unwrap();
            assert!(
                (out - expected).abs() < 1.0e-3,
                "{case}: V(2) at 2 ms is {out}, expected {expected}"
            );
        }
    }
}

/// A caller that hands the engine a ceiling past the run directly gets every
/// edge too: the tolerances scaled from the ceiling stop at the run's length.
#[test]
fn an_engine_ceiling_past_the_run_keeps_the_pulse_edge() {
    for dialect in DIALECTS {
        for max_step in [10.0, 1.0e10] {
            let result = run(dialect, max_step, max_step);
            assert_edge_and_end(&result, &format!("{dialect:?}, ceiling {max_step:e}"));
        }
    }
}
