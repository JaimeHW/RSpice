//! Run with `cargo test -p rspice-cli --test dc_allocations -- --nocapture`.
//! Compare the same solver output with and without the former owned projection.
#[path = "../../rspice-core/tests/common/allocations.rs"]
mod allocations;

use rspice_core::netlist::{DcSecondSweep, DcSweepSpec, Netlist};
use rspice_core::{Engine, NoAbort};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Stop(AtomicUsize);
impl rspice_core::AbortSignal for Stop {
    fn is_aborted(&self) -> bool {
        self.0.fetch_add(1, Ordering::Relaxed) > 1
    }
}

#[test]
fn preflight_counts_exactly_the_materialized_coordinates_without_allocating() {
    for spec in [
        DcSweepSpec::linear(-0.1, 1.0, 0.1),
        DcSweepSpec::linear(1.0, -0.1, -0.1),
        DcSweepSpec::linear(1.0, -0.1, 0.1),
        DcSweepSpec::linear(-f64::MAX, f64::MAX, f64::MAX),
        DcSweepSpec::linear(1e16, 1e16 + 10., 1.0),
        DcSweepSpec::list(vec![2.0, -1.0, 2.0]),
        DcSweepSpec::list(vec![1.0, f64::NAN]),
        DcSweepSpec::list(vec![1.0; 256]),
        DcSweepSpec::decade(1e-300, 1e300, 3),
        DcSweepSpec::octave(1.0, 1024., 20),
        DcSweepSpec::linear(0.0, 100_000.0, 1.0),
    ] {
        for limit in [0, 1, 16, 100_001] {
            let count = |abort: &dyn rspice_core::AbortSignal| {
                spec.mode
                    .point_count_bounded_with_abort(spec.start, spec.stop, spec.step, limit, abort)
            };
            let grid = |abort: &dyn rspice_core::AbortSignal| {
                spec.points_bounded_with_abort(limit, abort)
                    .map(|v| v.len())
            };
            let (actual, bytes) = allocations::measured(|| count(&NoAbort));
            let (expected, baseline) = allocations::measured(|| grid(&NoAbort));
            assert_eq!(bytes, 0);
            assert_eq!(actual, expected, "{spec:?}");
            if actual == Ok(100_001) {
                eprintln!("100001-point preflight: {baseline} -> {bytes} allocated bytes");
                assert!(baseline >= 100_001 * 8);
            }
            assert_eq!(
                count(&Stop(AtomicUsize::new(0))),
                grid(&Stop(AtomicUsize::new(0)))
            );
        }
    }
}

#[test]
fn native_projection_avoids_the_nested_sweep_copy() {
    for (name, outer) in [("source", "V2"), ("parameter", "p")] {
        let deck = format!(
            "grid\n.param p=1 q={{p*2}}\nV1 a 0 0\nV2 b 0 0\nV3 out 0 {{q}}\nR1 a b 1k\nR2 out 0 1k\n.dc V1 0 127 1 {outer} 1 16 1\n.meas dc x MAX {{q}}\n.end\n"
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let result = Engine::default()
            .run_nested_dc_analysis_with_abort(
                &netlist,
                "V1",
                &DcSweepSpec::linear(0., 127., 1.),
                &[DcSecondSweep::linear(outer.into(), 1., 16., 1.)],
                &NoAbort,
            )
            .unwrap();
        assert_eq!(result.points.len(), 2048);
        let measures = result.measurements_with_abort(&netlist, &NoAbort).unwrap();
        assert_eq!(
            measures[0].value,
            Some(if outer == "p" { 32.0 } else { 2.0 })
        );
        for _ in 0..3 {
            let (old, baseline) = allocations::measured_stats(|| {
                let cloned = result
                    .points
                    .iter()
                    .map(|p| (p.sweep_value, p.result.clone()))
                    .collect::<Vec<_>>();
                rspice_core::execution::dc_sweep_observable_series(&cloned)
            });
            let (new, borrowed) = allocations::measured_stats(|| {
                rspice_core::execution::dc_sweep_observable_series(&result.points)
            });
            assert_eq!(old, new);
            eprintln!(
                "2048-row {name} sweep observable projection: {baseline:?} -> {borrowed:?}"
            );
            assert!(borrowed.calls < baseline.calls);
            assert!(borrowed.bytes < baseline.bytes);
            assert!(borrowed.peak < baseline.peak);
        }
    }
}

#[test]
fn retained_bindings_are_bounded_and_assertion_projection_polls_abort() {
    let netlist = Netlist::parse("bounded\n.param p=1 q={p*2} unused={p*3}\nV1 a 0 {p}\nR1 a 0 1k\n.dc p 1 3 1\n.meas dc x MAX {q}\n.assert rail expr='p*2' max=3 level=error\n.end\n").unwrap();
    let run = |engine: Engine| {
        engine.run_nested_dc_analysis_with_abort(
            &netlist,
            "p",
            &DcSweepSpec::linear(1., 3., 1.),
            &[],
            &NoAbort,
        )
    };
    // One axis and two observed bindings. The third parameter is not retained.
    let mut config = Engine::default().config().clone();
    config.resource_limits.max_result_values = 8;
    assert!(
        matches!(run(Engine::new(config)), Err(rspice_core::SimulationError::ResourceLimit(err)) if err.requested == 9 && err.limit == 8)
    );
    let grid = run(Engine::default()).unwrap();
    let reports = grid.assertions_with_abort(&netlist, &NoAbort).unwrap();
    assert_eq!(reports.len(), 1);
    assert!(matches!(
        grid.assertions_with_abort(&netlist, &Stop(AtomicUsize::new(0))),
        Err(rspice_core::SimulationError::Aborted)
    ));
}
