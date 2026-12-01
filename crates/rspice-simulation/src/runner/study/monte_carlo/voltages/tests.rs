//! The voltage roster a deck's own study observes.

use super::*;
use rspice_core::NoAbort;

#[test]
fn all_node_monte_carlo_roster_does_not_require_a_nominal_operating_point() {
    // x=x^2+0.3 has no real solution. Elaboration still defines its voltage
    // roster, so drawing parameters can proceed without solving this circuit.
    let source = "Unsolvable nominal\n.param offset=0.3\nB1 out 0 V=V(out)^2+{offset}\nR1 out 0 1k\n.mc 2 uniform 1 seed 7 params offset\n.end\n";
    let (_, _, study, basis) = prepare_voltages_with_context(
        source,
        McVariationSource::ParameterTolerance,
        5,
        None,
        crate::engine_services::ServiceContext::with_defaults(None, &NoAbort),
    )
    .unwrap()
    .into_parts();
    assert!(study.measurements.contains(&"V(OUT)".into()));
    let mut changed = rspice_core::SimulationResult::new(1, 0);
    changed.node_names = vec!["0".into(), "different".into()];
    changed.node_voltages = vec![0.0, 1.0];
    assert!(matches!(
        basis.observe(changed),
        Err(SimulationError::InvalidConfig(_))
    ));
}
