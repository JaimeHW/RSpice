//! Compare over the real store: every setting two tests set differently is
//! listed under its page, and nothing they set alike is.

use super::*;
use crate::state::{DesignVariable, DesignVariableQuantity};
use crate::workbench::simulate::test_host::SimulateTestHost;

fn model() -> Model {
    let mut model = SimulateTestHost::harness().model;
    let first = open(&model);
    model.rename_test(first, "ota_ac").unwrap();
    model
}

fn open(model: &Model) -> SimulationPlanId {
    model.sim_setup.stable_analysis_plan().unwrap().id()
}

fn set_variable(model: &mut Model, name: &str, value: &str) {
    let open = open(model);
    let content = &mut model.workspace.content;
    content.migrate_active_plan_data(open);
    if let Some(variable) = content
        .plan_data_mut(open)
        .and_then(|payload| payload.design_variables.iter_mut().find(|v| v.name == name))
    {
        variable.expression = value.to_owned();
        return;
    }
    let variable = DesignVariable::new(
        name,
        value,
        DesignVariableQuantity::Capacitance,
        "",
        None,
        false,
    )
    .unwrap();
    content.add_design_variable(open, variable).unwrap();
}

fn rows(differences: &[Difference]) -> Vec<(&str, &str, Option<&str>, Option<&str>)> {
    differences
        .iter()
        .map(|difference| {
            (
                GROUPS[difference.group],
                difference.setting.as_str(),
                difference.first.as_deref(),
                difference.second.as_deref(),
            )
        })
        .collect()
}

/// A duplicate sets everything as its source does, so Compare lists
/// nothing.
#[test]
fn a_duplicate_differs_in_nothing() {
    let mut model = model();
    set_variable(&mut model, "CL", "1p");
    let first = open(&model);
    let copy = model.duplicate_test(first, "ota_ac copy").unwrap();
    assert_eq!(test_differences(&model, first, copy).unwrap(), []);
}

/// What a test names by an identity of its own, the analysis an output reads,
/// the transient an AC runs at, a goal's output, is the same in its copy, and
/// another is listed by its name.
#[test]
fn a_duplicate_that_names_its_own_analyses_and_outputs_differs_in_nothing() {
    use crate::simulation::plan::AnalysisKind;
    use rspice_simulation_contract::run_set::{GoalKind, OptimizationGoal};
    use rspice_simulation_contract::saved_output::{SavedOutput, SavedOutputCompatibility};
    use rspice_simulation_contract::small_signal_at::SmallSignalAt;

    let mut model = model();
    let first = open(&model);
    let plan = model.sim_setup.stable_analysis_plan_mut().unwrap();
    let (ac, _) = plan.insert(AnalysisKind::Ac).unwrap();
    let (transient, _) = plan.insert(AnalysisKind::Transient).unwrap();
    plan.set_instance_name(ac, "loop").unwrap();
    plan.set_instance_name(transient, "startup").unwrap();
    plan.edit(ac, |draft| {
        *draft.small_signal_at_mut().unwrap() = SmallSignalAt::TransientTimes {
            transient: Some(transient),
            times: "1m".to_owned(),
        };
    })
    .unwrap();
    let output = SavedOutput::new("BW", "V(out)", SavedOutputCompatibility::only(ac)).unwrap();
    model.sim_setup.run_set.optimization.goals = vec![OptimizationGoal {
        id: "bandwidth".to_owned(),
        output: output.id,
        kind: GoalKind::AtLeast,
        target: Some(1e6),
        weight: 1.0,
    }];
    let content = &mut model.workspace.content;
    content.migrate_active_plan_data(first);
    content.add_saved_output(first, output).unwrap();
    let copy = model.duplicate_test(first, "ota_ac copy").unwrap();
    assert_eq!(test_differences(&model, first, copy).unwrap(), []);

    let payload = model.workspace.content.plan_data_mut(copy).unwrap();
    let plan = model.sim_setup.stable_analysis_plan().unwrap();
    let transient = plan.instances().last().unwrap().id();
    payload.saved_outputs[0].compatible_analyses = SavedOutputCompatibility::only(transient);
    let differences = test_differences(&model, first, copy).unwrap();
    assert_eq!(
        rows(&differences),
        [(
            "Outputs",
            "BW · compatible analyses · analyses",
            Some("loop"),
            Some("startup")
        )]
    );
}

/// What two tests set differently is listed under the page it is set on,
/// what only one has beside a gap, and in the order of the pages.
#[test]
fn every_difference_is_listed_under_its_page() {
    let mut model = model();
    set_variable(&mut model, "CL", "1p");
    let first = open(&model);
    let second = model.duplicate_test(first, "ota_tran").unwrap();
    set_variable(&mut model, "CL", "2p");
    set_variable(&mut model, "IB", "10u");
    model.sim_setup.options.reltol = 4e-3;
    model.sim_setup.set_reference_pvt(85.0).unwrap();

    let differences = test_differences(&model, first, second).unwrap();
    let listed = rows(&differences);
    assert!(
        listed.contains(&("Variables", "CL", Some("1p"), Some("2p"))),
        "{listed:#?}"
    );
    assert!(
        listed.contains(&("Variables", "IB", None, Some("10u"))),
        "{listed:#?}"
    );
    assert!(
        listed.contains(&(
            "Corners & sweeps",
            "Reference temperature",
            Some("27 °C"),
            Some("85 °C")
        )),
        "{listed:#?}"
    );
    assert!(
        listed
            .iter()
            .any(|(group, setting, _, second)| *group == "Options"
                && *setting == "reltol"
                && *second == Some("0.004")),
        "{listed:#?}"
    );
    let groups = differences
        .iter()
        .map(|difference| difference.group)
        .collect::<Vec<_>>();
    assert!(groups.is_sorted(), "grouped in page order: {groups:?}");
    assert!(
        listed
            .iter()
            .all(|(_, setting, ..)| !setting.contains("revision")
                && !setting.contains("digest")
                && *setting != "id"),
        "{listed:#?}"
    );
}

/// However many settings differ, every one is listed.
#[test]
fn compare_names_every_difference() {
    let mut model = model();
    let first = open(&model);
    for index in 0..120 {
        set_variable(&mut model, &format!("W{index}"), "1u");
    }
    let second = model.duplicate_test(first, "ota_tran").unwrap();
    for index in 0..120 {
        set_variable(&mut model, &format!("W{index}"), "2u");
    }
    let differences = test_differences(&model, first, second).unwrap();
    assert_eq!(differences.len(), 120);
    assert_eq!(differences[119].setting, "W119");
    assert_eq!(
        model.sim_setup.plan_name(second).unwrap().as_str(),
        "ota_tran"
    );
}
