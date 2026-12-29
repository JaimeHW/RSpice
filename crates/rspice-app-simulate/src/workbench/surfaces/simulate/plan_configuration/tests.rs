//! The cells and the configurations a test can be given, over the real
//! store.

use super::*;
use crate::state::{
    Cell, ComponentType, ConfigurationBlackBoxPolicy, ConfigurationModelProfile,
    ConfigurationSetDefinition, Point, SchematicState, UnresolvedBindingPolicy, View, ViewType,
};
use crate::workbench::simulate::test_host::SimulateTestHost;

/// Give the project a second drawing, `bench`, which nothing places.
pub(in crate::workbench::surfaces::simulate) fn draw_bench(model: &mut Model) -> CellViewRef {
    let bench = CellViewRef::new("user", "bench", "schematic");
    let mut cell = Cell::new("bench");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    model
        .library_manager
        .get_library_mut("user")
        .expect("the project's library")
        .add_cell(cell);
    let mut drawing = SchematicState::default();
    drawing.add_component(ComponentType::Resistor, Point::new(20, 20));
    model
        .workspace
        .insert_schematic_editor(bench.key(), drawing);
    bench
}

/// A project with one drawing has nothing to choose. With two, a test
/// follows the project's top cell until it is given one of them, and one
/// whose cell has gone still says which it was. The top cell is listed by its
/// own name only for a test set to it.
#[test]
fn a_test_is_offered_a_cell_once_the_project_has_two_drawings() {
    let mut harness = SimulateTestHost::harness();
    assert!(CellChoices::of(&harness.model).is_none());

    let top = harness.model.plan_root_reference();
    let bench = draw_bench(&mut harness.model);
    let choices = CellChoices::of(&harness.model).expect("two drawings are a choice");
    let follows_top = format!("Top cell \u{b7} {}", top.cell);
    assert_eq!(choices.options, [follows_top.as_str(), "bench"]);
    assert_eq!(choices.selected(), follows_top);
    assert_eq!(choices.value(0), Some(None));
    assert_eq!(choices.value(1), Some(Some(bench.clone())));

    commit_simulated_cell(&mut harness.cx(), Some(top.clone())).expect("the test takes the cell");
    let choices = CellChoices::of(&harness.model).expect("two drawings are a choice");
    assert_eq!(
        choices.options,
        [follows_top.as_str(), "bench", top.cell.as_str()]
    );
    assert_eq!(choices.selected(), top.cell);
    assert_eq!(choices.value(2), Some(Some(top)));

    commit_simulated_cell(&mut harness.cx(), Some(bench.clone())).expect("the test takes the cell");
    assert_eq!(harness.model.plan_root_reference(), bench);
    let choices = CellChoices::of(&harness.model).expect("two drawings are a choice");
    assert_eq!(choices.options, [follows_top.as_str(), "bench"]);
    let selected = |model: &Model| CellChoices::of(model).map(|choices| choices.selected());
    assert_eq!(selected(&harness.model).as_deref(), Some("bench"));

    harness
        .model
        .workspace
        .content
        .schematic_buffers
        .remove(&bench.key());
    assert_eq!(
        selected(&harness.model).as_deref(),
        Some("bench (not in the project)")
    );
}

/// A configuration belongs to its top cell, so a test given another cell
/// goes back to the configuration used for runs, and one Undo gives both
/// back.
#[test]
fn a_test_given_another_cell_leaves_the_first_ones_configuration() {
    let mut harness = SimulateTestHost::harness();
    let bench = draw_bench(&mut harness.model);
    let root = harness.model.plan_root_reference();
    let release = harness
        .model
        .workspace
        .content
        .configuration_sets
        .create(ConfigurationSetDefinition {
            name: "Release".to_owned(),
            root,
            dut_path: "/".to_owned(),
            executable_view_policy: vec!["schematic".to_owned()],
            stop_views: Vec::new(),
            unresolved_policy: UnresolvedBindingPolicy::BlockNetlist,
            black_box_policy: ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
            overrides: Vec::new(),
            cell_bindings: Vec::new(),
            model_profile: ConfigurationModelProfile::ProjectRunSetSections,
            owner: "Test".to_owned(),
        })
        .expect("the project takes the configuration");
    let named = DesignConfiguration::Named(release);
    commit_design_configuration(&mut harness.cx(), named).expect("the test takes it");

    commit_simulated_cell(&mut harness.cx(), Some(bench.clone())).expect("the test takes the cell");
    let design = |model: &Model| {
        let design = model.sim_setup.design();
        (design.cell.cloned(), design.configuration)
    };
    assert_eq!(
        design(&harness.model),
        (Some(bench), DesignConfiguration::UsedForRuns)
    );

    harness
        .model
        .undo_simulation_setup()
        .expect("a step to undo")
        .expect("the step is undone");
    assert_eq!(design(&harness.model), (None, named));
}
