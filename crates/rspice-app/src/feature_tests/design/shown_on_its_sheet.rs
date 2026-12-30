//! A part or net a list names is shown on the sheet that draws it, in the
//! cell the list means: every "show me this" from outside the canvas.

use super::navigator::two_sheet_named_signals;
use super::stimulus_link_drawn::definition;
use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::design::navigator::tests::{add_master, placed};
use rspice_app_state::state::{
    CellViewRef, Component, ComponentType, InstancePath, NetLabel, Point, SchematicState,
    SheetDefinition,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::app::reveal::{
    named_net_in, placed_instance_in, placed_instances_here,
};

fn source(id: u64, name: &str, at: Point) -> Component {
    let mut source = Component::new(id, ComponentType::VoltageSource, at);
    source.name = name.to_owned();
    source
}

/// Give the drawing `key` a second sheet, `name`, holding `objects`, with
/// its first in front.
fn second_sheet(app: &mut RSpiceApp, key: &str, name: &str, all: &[u64], objects: &[u64]) {
    let management = &mut app.state.model.workspace.content.design_management;
    let first = management
        .bootstrap_for_cell_view(key, "First", all.iter().copied())
        .expect("the drawing takes a sheet catalog");
    let catalog = management
        .sheet_catalog_mut(key)
        .expect("the catalog was just made");
    let second = catalog
        .create_sheet(
            SheetDefinition {
                name: name.to_owned(),
            },
            Some(first),
        )
        .expect("a second sheet");
    catalog
        .assign_objects(catalog.revision(), second, objects.iter().copied())
        .expect("the objects take the second sheet");
    catalog.set_active(first).expect("the first is in front");
}

fn sheet_in_front(app: &RSpiceApp) -> String {
    let model = &app.state.model;
    model.sheet_name(model.active_sheet_id().expect("a sheet is active"))
}

/// Show in schematic from the Simulate workspace, for a part of the drawing
/// in front that its other sheet draws. The part used to be selected on the
/// sheet in view, which does not draw it.
#[test]
fn a_part_shown_from_another_page_brings_its_sheet_forward() {
    let mut app = two_sheet_named_signals();
    app.state.workbench.activate(Workspace::Simulate);

    placed_instance_in(&app.state.model, &mut app.state.workbench, None, 302);
    app.after_contribution();

    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert_eq!(sheet_in_front(&app), "Output stage");
    let model = &mut app.state.model;
    model.retain_selection_on_active_sheet();
    let editor = &model.schematic.session.editor;
    assert!(editor.selection.has_component(302));
    assert_eq!(editor.center_request, Some(Point::new(20, 20)));
}

/// The parts that read a variable are selected together, on the sheet of the
/// first of them.
#[test]
fn several_parts_shown_together_are_all_selected() {
    let mut app = two_sheet_named_signals();
    app.state.workbench.activate(Workspace::Simulate);

    placed_instances_here(&app.state.model, &mut app.state.workbench, &[302, 301]);
    app.after_contribution();

    assert_eq!(sheet_in_front(&app), "Output stage");
    let selection = &app.state.model.schematic.session.editor.selection;
    assert!(selection.has_component(302) && selection.has_component(301));
}

/// A source on the second sheet of a block is shown on that sheet. The block
/// used to open on the sheet last in front, centred on a place where nothing
/// is drawn.
#[test]
fn a_source_of_a_block_is_shown_on_the_sheet_that_draws_it() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Simulate);
    let parts = &mut app.state.model.schematic.document_mut_for_test().components;
    parts.push(placed(702, "XA", "work", "afe"));
    app.state.sync_active_schematic_to_workspace();
    let mut child = SchematicState::default();
    child.document_mut_for_test().components.extend([
        source(711, "V1", Point::new(40, 40)),
        source(712, "V2", Point::new(80, 60)),
    ]);
    add_master(&mut app.state.model, "work", "afe", child);
    let afe = CellViewRef::new("work", "afe", "schematic");
    second_sheet(&mut app, &afe.key(), "Output", &[711, 712], &[712]);
    let inside = InstancePath::root().child("XA").expect("a legal name");

    placed_instance_in(
        &app.state.model,
        &mut app.state.workbench,
        Some(&inside),
        712,
    );
    app.after_contribution();

    let content = &app.state.model.workspace.content;
    assert_eq!(content.active_view, afe);
    assert_eq!(content.occurrence_path(), inside);
    assert_eq!(sheet_in_front(&app), "Output");
    let selection = &app.state.model.schematic.session.editor.selection;
    assert!(selection.has_component(712));
}

/// A net a netlist line names is shown on the sheet that draws it.
#[test]
fn a_net_shown_from_another_page_brings_its_sheet_forward() {
    let mut app = two_sheet_named_signals();
    let at = {
        let model = &app.state.model;
        let part = model
            .schematic
            .document()
            .components
            .iter()
            .find(|part| part.id == 302)
            .expect("the fixture's second source");
        model
            .schematic_symbol_context()
            .named_terminal_points(part)
            .first()
            .expect("a source has pins")
            .1
    };
    let document = app.state.model.schematic.document_mut_for_test();
    document
        .net_labels
        .push(NetLabel::new(303, at, "bias_out".to_owned()));
    app.state.sync_active_schematic_to_workspace();
    let content = &mut app.state.model.workspace.content;
    let key = content.active_schematic_reference().key();
    let catalog = content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("the fixture has sheets");
    let second = catalog.sheets()[1].id();
    catalog
        .assign_objects(catalog.revision(), second, [303])
        .expect("the label takes the second sheet");
    app.state.workbench.activate(Workspace::Netlist);

    assert!(named_net_in(
        &mut app.state.model,
        &mut app.state.workbench,
        "bias_out"
    ));

    assert_eq!(sheet_in_front(&app), "Output stage");
    let editor = &app.state.model.schematic.session.editor;
    assert_eq!(
        editor.net_highlight.selected_net_name.as_deref(),
        Some("bias_out")
    );
    assert!(editor.center_request.is_some());
}

/// Two cells may hold a source of one id and name. An entry of a stimulus's
/// Used by list opens the cell it names, not the one the test simulates.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_user_of_a_stimulus_opens_in_the_cell_its_entry_names() {
    use crate::feature_tests::replay::Replay;
    use egui::accesskit::Role;

    let mut replay = Replay::new();
    let app = &mut replay.app;
    let supply = definition("supply", ComponentType::VoltageSource, "3.3", "");
    let mut follower = source(731, "V1", Point::new(40, 40));
    supply.use_on(&mut follower).expect("it follows the supply");
    let parts = &mut app.state.model.schematic.document_mut_for_test().components;
    parts.push(follower.clone());
    app.state.sync_active_schematic_to_workspace();
    let mut other = SchematicState::default();
    other.document_mut_for_test().components.push(follower);
    add_master(&mut app.state.model, "work", "tb_b", other);
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(supply)
        .expect("insert");
    app.state.design.selected_stimulus_definition = Some("supply".to_owned());
    app.state.workbench.activate(Workspace::Stimulus);

    let controls = replay.frames(Vec::new());
    let entries = controls
        .iter()
        .filter(|control| control.label == "Show in schematic" && control.role == Role::Button)
        .map(|control| control.center)
        .collect::<Vec<_>>();
    assert_eq!(entries.len(), 2, "one entry for each cell");
    let mut opened = Vec::new();
    for at in entries {
        replay.app.state.workbench.activate(Workspace::Stimulus);
        replay.frames(Vec::new());
        replay.press_at(at);
        opened.push(
            replay
                .app
                .state
                .model
                .workspace
                .content
                .active_view
                .cell
                .clone(),
        );
    }
    opened.sort();
    opened.dedup();
    assert_eq!(opened.len(), 2, "each entry opens its own cell: {opened:?}");
    assert!(opened.contains(&"tb_b".to_owned()));
}
