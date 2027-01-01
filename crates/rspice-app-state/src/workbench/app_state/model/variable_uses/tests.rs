//! Which tests read a variable that several share.

use super::*;
use crate::simulation::plan::{AnalysisDraft, SimulationPlan};
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;

fn variable(name: &str, expression: &str) -> DesignVariable {
    DesignVariable::new(
        name,
        expression,
        DesignVariableQuantity::Dimensionless,
        "",
        None,
        false,
    )
    .expect("a well-formed variable")
}

/// Every transient of the open test stops at `{tstop}`.
fn stop_at_tstop(plan: &mut SimulationPlan) {
    let transient = plan.instances()[0].id();
    plan.edit(transient, |draft| {
        if let AnalysisDraft::Transient(draft) = draft {
            draft.stop = "{tstop}".to_owned();
        }
    })
    .expect("its settings");
}

/// A variable that only other variables or an analysis read has uses, and a
/// shared one has those of every test that does not set the name itself.
#[test]
fn a_shared_variable_is_read_in_every_test_that_does_not_set_it() {
    let mut model = Model::session_start();
    let first = model.sim_setup.stable_analysis_plan().unwrap().id();
    stop_at_tstop(model.sim_setup.stable_analysis_plan_mut().unwrap());
    let first_name = model.sim_setup.plan_name(first).unwrap().to_string();
    model.add_test("ota_tran").unwrap();
    model
        .edit_shared_variables("adding shared variables", |shared| {
            shared.push(variable("period", "1u"));
            shared.push(variable("tstop", "5*period"));
            Ok(())
        })
        .unwrap();
    let uses = model.variable_uses();
    assert_eq!(uses.places("period"), ["variable tstop"]);
    assert_eq!(
        uses.places("tstop"),
        [format!("Transient Stop time in {first_name}")]
    );
    assert!(
        Arc::ptr_eq(&uses, &model.variable_uses()),
        "read once for each change"
    );

    // A test that sets the name itself reads its own value and no longer the
    // shared one.
    model
        .workspace
        .content
        .plan_data_mut(first)
        .expect("its page's data")
        .design_variables
        .push(variable("tstop", "2u"));
    assert!(model.variable_uses().places("tstop").is_empty());
}
