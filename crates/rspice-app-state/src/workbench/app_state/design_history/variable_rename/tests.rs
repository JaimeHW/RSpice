//! A variable's new name in the test that holds it, and in the parts on the
//! drawing, each in one step of Undo.

use super::*;
use crate::simulation::plan::AnalysisDraft;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
use rspice_simulation_contract::options::NodeVoltage;
use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};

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

/// One step renames a variable with every place of its test that reads it,
/// and one Undo takes all of it back.
#[test]
fn a_rename_reaches_every_place_of_the_test_in_one_step() {
    let mut model = Model::session_start();
    let plan = model.sim_setup.stable_analysis_plan().unwrap().id();
    let period = variable("period", "1u");
    let id = period.id;
    model
        .workspace
        .content
        .ensure_active_plan_data(plan)
        .design_variables = vec![period, variable("tstop", "5*period")];
    let analyses = model.sim_setup.stable_analysis_plan_mut().unwrap();
    let transient = analyses.instances()[0].id();
    analyses
        .edit(transient, |draft| {
            if let AnalysisDraft::Transient(draft) = draft {
                draft.step = "{period/100}".to_owned();
            }
        })
        .unwrap();
    let mut row = RunSetDimension::new("row", RunSetDimensionKind::Parameter, &["1u", "2u"]);
    row.name = "period".to_owned();
    row.target = AxisTarget::Variable {
        name: Some("period".to_owned()),
    };
    model.sim_setup.run_set.dimensions.push(row);
    model
        .sim_setup
        .options
        .initial_conditions
        .push(NodeVoltage {
            net: "out".to_owned(),
            value: "period*1meg".to_owned(),
        });
    let before = model.variable_uses();
    assert_eq!(before.places("period").len(), 4);

    let places = model.rename_variable(plan, id, "cycle").unwrap();
    assert_eq!(places, 4);
    let after = model.variable_uses();
    assert!(after.places("period").is_empty());
    assert_eq!(after.places("cycle").len(), 4);
    let names = |model: &Model| {
        model
            .variables_of_test(plan)
            .iter()
            .map(|variable| (variable.name.clone(), variable.expression.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&model),
        [
            ("cycle".to_owned(), "1u".to_owned()),
            ("tstop".to_owned(), "5*cycle".to_owned())
        ]
    );

    model.undo_simulation_setup().unwrap().unwrap();
    assert_eq!(*model.variable_uses(), *before);
    model.redo_simulation_setup().unwrap().unwrap();
    assert_eq!(*model.variable_uses(), *after);
}

/// The parts that read the old name take the new one when asked, as a step
/// that Undo reaches from Simulate. What is not a part's own field is named.
#[test]
fn the_parts_on_the_drawing_take_the_name_in_a_step_of_their_own() {
    use crate::state::{ComponentType, Point};
    let mut model = Model::session_start();
    let drawing = model.schematic.document_mut_for_test();
    for (id, name, value) in [
        (901, "R3", "{load}"),
        (902, "R4", "load/2"),
        (903, "R5", "1k"),
    ] {
        drawing.components.push(
            Component::new(id, ComponentType::Resistor, Point::origin())
                .with_name_value(name, value),
        );
    }
    let readers = model.variable_on_drawings("LOAD", "rl");
    assert_eq!(readers.places, ["R3 value", "R4 value"]);
    assert!(readers.kept.is_empty());
    assert!(model.variable_on_drawings("rl", "load").places.is_empty());

    assert_eq!(model.rename_variable_on_drawings("load", "rl"), Ok(2));
    let value = |id: u64| {
        let parts = &model.schematic.document().components;
        parts
            .iter()
            .find(|part| part.id == id)
            .unwrap()
            .value
            .clone()
    };
    assert_eq!([value(901), value(902), value(903)], ["{rl}", "rl/2", "1k"]);
    assert!(model.next_project_step_is_from_simulate(true));
}
