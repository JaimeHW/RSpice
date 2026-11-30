//! Plan tests enforce which analysis owns numerical defaults and seeded options.

use super::*;
use NumericOverrideOption as O;

fn accepts(plan: &SimulationPlan, id: AnalysisInstanceId, option: O) -> bool {
    option
        .refusal_for_instance(plan.instance(id).unwrap().kind(), plan.solver_ownership(id))
        .is_none()
}

fn set(
    plan: &mut SimulationPlan,
    id: AnalysisInstanceId,
    option: O,
    value: &str,
) -> Result<(), String> {
    let instance = plan.instance(id).unwrap();
    let mut record = instance.numeric_override().cloned().unwrap_or_default();
    record.set_for_instance(instance.kind(), plan.solver_ownership(id), option, value)?;
    plan.set_numeric_override(id, Some(record))
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[test]
fn multirate_envelope_owns_numerics_and_keeps_reporting_and_dc_guess_options() {
    let mut plan = SimulationPlan::empty();
    let envelope = plan.insert(AnalysisKind::Envelope).unwrap().0;
    assert!(accepts(&plan, envelope, O::Itl4));
    plan.edit(envelope, |draft| {
        let AnalysisDraft::Envelope(state) = draft else {
            unreachable!()
        };
        state.multirate_enabled = true;
    })
    .unwrap();
    for option in [
        O::Itl4,
        O::MaximumTimestep,
        O::IntegrationMethod,
        O::Chgtol,
        O::HbInitialState,
        O::RetainEverySignal,
        O::Itl1,
        O::Reltol,
    ] {
        assert!(!accepts(&plan, envelope, option), "{option:?}");
    }
    assert!(accepts(&plan, envelope, O::StrobeInterval));
    assert!(accepts(&plan, envelope, O::OutputTimePoints));
    assert!(set(&mut plan, envelope, O::Itl4, "99").is_err());
    plan.edit(envelope, |draft| {
        let AnalysisDraft::Envelope(state) = draft else {
            unreachable!()
        };
        state.multirate.dc_initialization = true;
    })
    .unwrap();
    assert!(accepts(&plan, envelope, O::Itl1));
    assert!(accepts(&plan, envelope, O::Reltol));
    assert!(!accepts(&plan, envelope, O::Itl4));
    set(&mut plan, envelope, O::Itl1, "123").unwrap();
    set(&mut plan, envelope, O::StrobeInterval, "1u").unwrap();
    // A record saved before mode-aware applicability may contain controls
    // that never governed this solve. Restore retires only those entries.
    let index = plan.index_of(envelope).unwrap();
    plan.instances[index]
        .numeric_override
        .as_mut()
        .unwrap()
        .set_for_instance(AnalysisKind::Envelope, SolverOwnership::NONE, O::Itl4, "99")
        .unwrap();
    let mut restored: SimulationPlan =
        serde_json::from_slice(&serde_json::to_vec(&plan).unwrap()).unwrap();
    restored.prepare_after_restore();
    let record = restored
        .instance(envelope)
        .unwrap()
        .numeric_override()
        .unwrap();
    assert!(record.stated(O::Itl4).is_none());
    assert!(record.stated(O::Itl1).is_some());
    assert!(record.stated(O::StrobeInterval).is_some());
    assert_eq!(restored.revision(), plan.revision());
}
