//! Account separately for coordinate replay, engine state and elaboration.
#[path = "../../rspice-core/tests/common/allocations.rs"]
mod allocations;
use allocations::measured_stats;
use rspice_core::execution::DeckPlan;
use rspice_core::execution::PreparedOperatingPoint;
use rspice_core::{Engine, Netlist, NoAbort, SimulationError};

#[test]
fn prepared_points_consume_own_state_once_and_honor_cancellation() {
    // Warm the built-in code model catalogue. An empty circuit should
    // retain a shared reference without rebuilding the catalogue.
    drop(rspice_core::CircuitData::new());
    // The catalogue is built at its first use.
    let (_, registry) = measured_stats(|| {
        let registry = rspice_core::xspice::CodeModelRegistry::with_builtins();
        assert!(!registry.is_empty());
        registry
    });
    let (_, empty) = measured_stats(rspice_core::CircuitData::new);
    assert!(empty.calls < registry.calls);
    assert!(empty.peak < registry.peak);
    let netlist = Netlist::parse(
        "size\nV1 out 0 1\nR1 out 0 {p}\n.param p=1\n.step param p 1 128 1\n.op\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let limits = engine.config().resource_limits;
    let plan = DeckPlan::from_netlist_with_abort(&netlist, &limits, &NoAbort).unwrap();
    let materializer = engine
        .prepare_deck_plan_materializer_with_abort(&netlist, &plan, &NoAbort)
        .unwrap();
    for i in [0, 1, 127] {
        let (coordinate, deck_bytes) = measured_stats(|| {
            materializer
                .materialize_coordinate_with_abort(i, &NoAbort)
                .unwrap()
        });
        let (engine, engine_bytes) = measured_stats(Engine::default);
        let (prepared, circuit_bytes) = measured_stats(|| {
            PreparedOperatingPoint::prepare(engine, coordinate, &NoAbort).unwrap()
        });
        eprintln!(
            "coordinate {i}, deck {deck_bytes:?}, engine {engine_bytes:?}, circuit {circuit_bytes:?}"
        );
        let (solved, _) = allocations::measured(|| prepared.solve_with_abort(&NoAbort).unwrap());
        assert!((solved.0.branch_currents[0] + 1. / ((i + 1) as f64)).abs() < 1e-12);
        assert!(matches!(
            prepared.solve_with_abort(&NoAbort),
            Err(SimulationError::Circuit(_))
        ));
    }
    struct Stop;
    impl rspice_core::AbortSignal for Stop {
        fn is_aborted(&self) -> bool {
            true
        }
    }
    let coordinate = materializer
        .materialize_coordinate_with_abort(3, &NoAbort)
        .unwrap();
    let prepared =
        PreparedOperatingPoint::prepare(Engine::default(), coordinate, &NoAbort).unwrap();
    assert!(matches!(
        prepared.solve_with_abort(&Stop),
        Err(SimulationError::Aborted)
    ));
}
