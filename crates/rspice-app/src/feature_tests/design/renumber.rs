//! Design ▸ Renumber parts: new names in drawing order, each drawing on its
//! own, the references that name a renamed part following it, as one undo
//! step.

use crate::workbench::app::RSpiceApp;
use rspice_app_design::workbench::app::dialogs::renumber::{
    RenumberDialogState, RenumberOutcome, apply_renumbering,
};
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_state::product::SimulationPlanId;
use rspice_app_state::state::{
    CellViewRef, ComponentType, LibraryCellInstance, Point, SavedOutput, SavedOutputCompatibility,
    SchematicObjectKey, SchematicProbe, SchematicState, SimulationPlanPayload,
    SimulationPlanPayloadRecord, View, ViewType,
};
use rspice_app_state::workbench::app_state::design_history::schematic_for_reference;
use rspice_app_workbench::workbench::framework::command_registry::ids;

/// Add a part of `kind` to `schematic` at `x` on one row, named `name`.
fn named(schematic: &mut SchematicState, kind: ComponentType, x: i32, name: &str) -> u64 {
    let id = schematic.add_component(kind, Point::new(x, 0));
    schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .unwrap()
        .name = name.to_owned();
    id
}

/// An open project whose drawing in front holds R5, R2 and R9, read left to
/// right as R2, R9, R5, and places the `filter` block as X4 at the right.
/// The block's own drawing holds R7 left of R3. A probe in front and a
/// saved output both read `I(R5)`.
fn project() -> (RSpiceApp, CellViewRef, CellViewRef, SimulationPlanId) {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state
        .model
        .workspace
        .ensure_library_model(&mut app.state.model.library_manager);
    let top = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference();
    let block = CellViewRef::new(&top.library, "filter", "schematic");
    app.state
        .model
        .library_manager
        .get_library_mut(&block.library)
        .unwrap()
        .get_or_create_cell(&block.cell)
        .add_view(View::new("schematic", ViewType::Schematic));
    let mut drawing = SchematicState::default();
    named(&mut drawing, ComponentType::Resistor, 0, "R7");
    named(&mut drawing, ComponentType::Resistor, 100, "R3");
    app.state
        .model
        .workspace
        .insert_schematic_editor(block.key(), drawing);

    let schematic = &mut app.state.model.schematic;
    named(schematic, ComponentType::Resistor, 300, "R5");
    named(schematic, ComponentType::Resistor, 100, "R2");
    named(schematic, ComponentType::Resistor, 200, "R9");
    let instance = schematic.add_library_cell_component(
        Point::new(400, 0),
        LibraryCellInstance::new(&block.library, &block.cell, &block.view),
    );
    schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == instance)
        .unwrap()
        .name = "X4".to_owned();
    schematic.document_mut_for_test().probes = vec![
        SchematicProbe::new(900, Point::new(300, 40), "I(R5)", Some("I(R5)".to_owned())).unwrap(),
    ];
    schematic.recalculate_runtime_state();
    schematic.init_undo_history();
    let plan = SimulationPlanId::new();
    app.state
        .model
        .workspace
        .content
        .simulation_plan_payloads
        .push(SimulationPlanPayloadRecord {
            plan_id: plan,
            payload: SimulationPlanPayload {
                saved_outputs: vec![
                    SavedOutput::new(
                        "load current",
                        "I(R5)",
                        SavedOutputCompatibility::AllCompatibleAnalyses,
                    )
                    .unwrap(),
                ],
                ..Default::default()
            },
        });
    app.state.sync_active_schematic_to_workspace();
    (app, top, block, plan)
}

/// The names of the parts of `drawing`, in the order they were placed.
fn names(app: &RSpiceApp, drawing: &CellViewRef) -> Vec<String> {
    schematic_for_reference(&app.state.model, drawing)
        .expect("the drawing is open")
        .design
        .document()
        .components
        .iter()
        .map(|component| component.name.clone())
        .collect()
}

/// What reads the part that was R5: the probe in front and the saved
/// output.
fn readers(app: &RSpiceApp, plan: SimulationPlanId) -> (Option<String>, String) {
    (
        app.state.model.schematic.document().probes[0]
            .source_expression
            .clone(),
        app.state
            .model
            .workspace
            .content
            .plan_data(plan)
            .unwrap()
            .saved_outputs[0]
            .source_expression
            .clone(),
    )
}

/// Every drawing of the hierarchy, the block's among them, is numbered from
/// 1 on its own: the block's parts become R1 and R2, not R4 and R5 after
/// the drawing that places it. Numbered again, the names run in order.
#[test]
fn every_drawing_in_the_hierarchy_is_numbered_on_its_own() {
    let (mut app, top, block, _) = project();
    assert!(app.command_key_enabled(DesignCommand::RenumberParts.key()));
    app.execute_command_key(DesignCommand::RenumberParts.key());
    assert!(app.state.design.renumber_parts.open);

    let dialog = &mut app.state.design.renumber_parts;
    dialog.choose_scope(2);
    let plan = dialog.plan(&app.state.model).clone();
    assert_eq!(plan.outcome, RenumberOutcome::Renames(6));
    assert_eq!(plan.groups.len(), 2, "one group of rows per drawing");
    assert_eq!(apply_renumbering(dialog, &mut app.state.model), Ok(6));
    assert!(!app.state.design.renumber_parts.open);

    assert_eq!(names(&app, &top), ["R3", "R1", "R2", "X1"]);
    assert_eq!(names(&app, &block), ["R1", "R2"]);

    let mut again = RenumberDialogState::default();
    again.choose_scope(2);
    assert_eq!(
        again.plan(&app.state.model).outcome,
        RenumberOutcome::InOrder
    );
}

/// This drawing reaches only the drawing in front: the block keeps its
/// names.
#[test]
fn this_drawing_leaves_the_blocks_below_it_alone() {
    let (mut app, top, block, _) = project();
    let mut dialog = RenumberDialogState::default();
    dialog.choose_scope(1);
    assert_eq!(apply_renumbering(&mut dialog, &mut app.state.model), Ok(4));
    assert_eq!(names(&app, &top), ["R3", "R1", "R2", "X1"]);
    assert_eq!(names(&app, &block), ["R7", "R3"]);
}

/// A part whose Keep box is ticked keeps its name, and no other part of its
/// drawing is given it.
#[test]
fn a_kept_part_keeps_its_name() {
    let (mut app, top, _, _) = project();
    let kept = app.state.model.schematic.document().components[0].id;
    let mut dialog = RenumberDialogState::default();
    dialog.choose_scope(1);
    dialog.keep_part(&SchematicObjectKey::new(&top.key(), kept).unwrap(), true);
    assert_eq!(apply_renumbering(&mut dialog, &mut app.state.model), Ok(3));
    assert_eq!(names(&app, &top), ["R5", "R1", "R2", "X1"]);
}

/// Every part is listed. One named by a word starts with Keep ticked and
/// takes a number once it is unticked, and a placed cell keeps the letters it
/// was placed with, or else those of its name.
#[test]
fn a_word_is_kept_until_it_is_unticked_and_a_cell_keeps_its_letters() {
    let (mut app, top, block, _) = project();
    let schematic = &mut app.state.model.schematic;
    let mut op_amp = LibraryCellInstance::new(&block.library, &block.cell, &block.view);
    op_amp.reference_prefix = Some("U".to_owned());
    schematic.add_library_cell_component(Point::new(500, 0), op_amp);
    let components = &mut schematic.document_mut_for_test().components;
    components[1].name = "Rload".to_owned();
    components[3].name = "IC4".to_owned();
    components[4].name = "U7".to_owned();
    let load = components[1].id;
    app.state.sync_active_schematic_to_workspace();

    let mut dialog = RenumberDialogState::default();
    dialog.choose_scope(1);
    let plan = dialog.plan(&app.state.model);
    let rows = (plan.rows.iter())
        .map(|row| (&*row.name, &*row.new_name, row.keep))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            ("Rload", "Rload", true),
            ("R9", "R1", false),
            ("R5", "R2", false),
            ("IC4", "IC1", false),
            ("U7", "U1", false),
        ]
    );

    dialog.keep_part(&SchematicObjectKey::new(&top.key(), load).unwrap(), false);
    assert_eq!(apply_renumbering(&mut dialog, &mut app.state.model), Ok(5));
    assert_eq!(names(&app, &top), ["R3", "R1", "R2", "IC1", "U1"]);
}

/// The probe and the saved output that read the part follow it to its new
/// name, and one Undo takes every name in every drawing back with them.
#[test]
fn one_undo_restores_every_name_and_what_reads_them() {
    let (mut app, top, block, plan) = project();
    let before = (names(&app, &top), names(&app, &block), readers(&app, plan));
    let mut dialog = RenumberDialogState::default();
    dialog.choose_scope(2);
    apply_renumbering(&mut dialog, &mut app.state.model).unwrap();
    assert_eq!(
        readers(&app, plan),
        (Some("I(R3)".to_owned()), "I(R3)".to_owned())
    );

    app.execute_command_key(ids::UNDO);
    assert_eq!(
        (names(&app, &top), names(&app, &block), readers(&app, plan)),
        before
    );
}
