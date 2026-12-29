//! What a PWL source holds before its TD, inline and from a file, at the
//! operating point and through the transient.
//!
//! Oracles, run on `V1 1 0 PWL(0 1.8 1m 1.8) TD=10u` into 1k (and the same
//! two points as `PWL FILE tbl.txt TD=10u`):
//! - QSPICE: `.op` V(1) = 1.8, and the transient is 1.8 from t = 0 through
//!   TD, inline and file alike.
//! - ngspice-46: `.op` V(1) = 1.8, transient 1.8 from t = 0.
//! - Xyce 7.10: `.op` V(1) = 0, transient 0 until TD, inline and file alike.
//!   Its transient then fails at TD, where the source steps to 1.8 at the
//!   breakpoint itself, and so does the Xyce dialect's; its runs here stop
//!   before TD.

use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::Netlist;

const TD: f64 = 10.0e-6;

/// The value a sampled trace takes at `time`, between its two neighbours.
fn trace_at(times: &[f64], values: &[f64], time: f64) -> f64 {
    let upper = times.partition_point(|&t| t < time);
    if times.get(upper) == Some(&time) || upper == 0 {
        return values[upper];
    }
    let (t0, t1) = (times[upper - 1], times[upper]);
    let weight = (time - t0) / (t1 - t0);
    values[upper - 1] * (1.0 - weight) + values[upper] * weight
}

/// `.op` V(1) and V(2), then the transient's V(1) and V(2) at t = 0, at
/// TD / 2 and at every accepted point before TD, all against the oracle's
/// value before TD; a run to `tstop` past TD also reaches the table's level.
fn check(deck: &str, dialect: SpiceDialect, before_td: [f64; 2], tstop: f64) {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
    let op = engine.run_dc_op(&netlist).expect("operating point solves");
    let nodes = [("1", before_td[0], 1.8), ("2", before_td[1], 1.0)];
    for (node, expected, _) in nodes {
        let actual = op.try_voltage_named(node).expect("node solved");
        assert!(
            (actual - expected).abs() < 1e-12,
            "{dialect:?} .op V({node}) = {actual}, oracle {expected}\n{deck}"
        );
    }
    let result = engine
        .run_tran(&netlist, tstop, 0.5e-6)
        .unwrap_or_else(|error| panic!("{dialect:?} transient: {error:?}\n{deck}"));
    for (node, expected, level) in nodes {
        let index = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .expect("node retained");
        let trace = &result.voltages[index];
        for time in [0.0, 0.5 * TD] {
            let actual = trace_at(&result.time, trace, time);
            assert!(
                (actual - expected).abs() < 1e-12,
                "{dialect:?} V({node}) at {time:e} = {actual}, oracle {expected}\n{deck}"
            );
        }
        for (time, actual) in result.time.iter().zip(trace) {
            if *time < TD {
                assert!(
                    (actual - expected).abs() < 1e-12,
                    "{dialect:?} V({node}) at {time:e} = {actual}, oracle {expected}\n{deck}"
                );
            }
        }
        if tstop > 2.0 * TD {
            let after = trace_at(&result.time, trace, 2.0 * TD);
            assert!(
                (after - level).abs() < 1e-12,
                "{dialect:?} V({node}) after TD = {after}\n{deck}"
            );
        }
    }
}

/// QSPICE and ngspice hold the first value before TD, and the operating
/// point takes it. RSpice's own rules and the ngspice dialect follow them;
/// the Xyce dialect follows Xyce's 0.
#[test]
fn a_delayed_inline_pwl_holds_its_first_value_before_td() {
    let deck = "pwl td\nV1 1 0 PWL(0 1.8 1m 1.8) TD=10u\nR1 1 0 1k\n\
                I1 0 2 PWL(0 1m 1m 1m) TD=10u\nR2 2 0 1k\n.end\n";
    check(deck, SpiceDialect::BestAvailable, [1.8, 1.0], 3.0 * TD);
    check(deck, SpiceDialect::Ngspice, [1.8, 1.0], 3.0 * TD);
    check(deck, SpiceDialect::Xyce, [0.0, 0.0], 0.8 * TD);
}

#[test]
fn a_delayed_pwl_file_holds_its_first_value_before_td() {
    let directory =
        std::env::temp_dir().join(format!("rspice-pwl-before-delay-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("temporary directory");
    let volts = directory.join("volts.txt");
    let amps = directory.join("amps.txt");
    std::fs::write(&volts, "0 1.8\n1e-3 1.8\n").expect("write the table");
    std::fs::write(&amps, "0 1e-3\n1e-3 1e-3\n").expect("write the table");
    let path = |file: &std::path::Path| file.display().to_string().replace('\\', "/");
    let deck = format!(
        "pwl file td\nV1 1 0 PWL(FILE='{}' TD=10u)\nR1 1 0 1k\n\
         I1 0 2 PWL(FILE='{}' TD=10u)\nR2 2 0 1k\n.end\n",
        path(&volts),
        path(&amps)
    );
    check(&deck, SpiceDialect::BestAvailable, [1.8, 1.0], 3.0 * TD);
    check(&deck, SpiceDialect::Ngspice, [1.8, 1.0], 3.0 * TD);
    check(&deck, SpiceDialect::Xyce, [0.0, 0.0], 0.8 * TD);
    let _ = std::fs::remove_dir_all(&directory);
}

/// Xyce 7.10 with TIMEINT ERROPTION=1 samples the activated value at TD
/// even when the first table entry occurs later.
#[test]
fn xyce_activates_a_pwl_before_its_first_shifted_knot() {
    let path =
        std::env::temp_dir().join(format!("rspice-pwl-activation-{}.txt", std::process::id()));
    std::fs::write(&path, "1e-9 1\n2e-9 1\n").unwrap();
    let netlist = Netlist::parse(&format!(
        "PWL activation\nV1 a 0 PWL(1n 1 2n 1) TD=2.09e-9\nR1 a 0 1k\n\
          V2 b 0 PWL(FILE='{}' TD=2.19e-9)\nR2 b 0 1k\n.end",
        path.display().to_string().replace('\\', "/")
    ))
    .unwrap();
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce));
    let events = engine
        .transient_source_event_times_with_abort(&netlist, 10e-9, 2e-9, &[], &rspice_core::NoAbort)
        .unwrap();
    let result = engine.run_tran(&netlist, 10e-9, 2e-9).unwrap();
    let _ = std::fs::remove_file(path);
    for (node, td) in [("a", 2.09e-9), ("b", 2.19e-9)] {
        assert!(events.contains(&td), "{events:?}");
        let i = result.time.iter().position(|t| *t == td).unwrap();
        let trace = result.try_voltage_waveform_named(node).unwrap();
        assert_eq!([trace[i - 1], trace[i]], [0.0, 1.0]);
    }
}
