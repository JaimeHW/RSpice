//! The periodic carrier a consumer analysis is bound to.
use rspice_simulation_contract::analysis_kind::AnalysisKind;
use rspice_simulation_contract::plan_model::{FrozenAnalysisInstance, FrozenSimulationPlan};

/// Select the same frozen carrier for solver options and periodic consumer
/// basis. The projection remains for legacy builders, not producer identity.
pub fn bound_periodic_producer<'a>(
    plan: &'a FrozenSimulationPlan,
    instance: &FrozenAnalysisInstance,
) -> Result<Option<&'a FrozenAnalysisInstance>, String> {
    if !instance.kind().inherits_periodic_solver_options() {
        return Ok(None);
    }
    let carriers = instance
        .dependencies()
        .iter()
        .filter_map(|edge| {
            plan.instances().iter().find(|producer| {
                producer.id() == edge.target()
                    && matches!(
                        producer.kind(),
                        AnalysisKind::Pss | AnalysisKind::HarmonicBalance | AnalysisKind::Qpss
                    )
            })
        })
        .collect::<Vec<_>>();
    let [carrier] = carriers.as_slice() else {
        return Err(format!(
            "{} requires exactly one bound periodic producer for its solver options",
            instance.display_name()
        ));
    };
    Ok(Some(carrier))
}
