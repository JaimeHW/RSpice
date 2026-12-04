//! The inspector drawn through a whole application: the sheet an inspected object names and
//! the models a bound instance is offered.

use super::inspector::app_with_model_bound_instance;
use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::design::inspector::component::{
    bound_model_choices, catalog_model_location,
};
use rspice_app_design::workbench::design::inspector::tests::painted_panel;
use rspice_app_design::workbench::design::inspector::*;
use rspice_app_state::state::{Point, SchematicProbe};

/// One retained probe on a cell view whose sheet catalog holds `sheets`
/// sheets. With two, the probe is assigned to the second one.
#[cfg(not(target_arch = "wasm32"))]
fn app_with_probe_on_last_sheet(sheets: usize) -> (RSpiceApp, u64) {
    use rspice_app_state::state::SheetDefinition;

    const PROBE: u64 = 77;
    let mut app = RSpiceApp::test_instance();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .probes
        .push(
            SchematicProbe::new(
                PROBE,
                Point::new(10, 20),
                "V(OUT)",
                Some("V(OUT)".to_owned()),
            )
            .expect("the fixture probe is well formed"),
        );
    app.state.sync_active_schematic_to_workspace();

    let key = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let first = app
        .state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&key, "Input stage", [PROBE])
        .expect("the fixture cell view takes a sheet catalog");
    if sheets > 1 {
        let catalog = app
            .state
            .model
            .workspace
            .content
            .design_management
            .sheet_catalog_mut(&key)
            .expect("the catalog was just bootstrapped");
        let second = catalog
            .create_sheet(
                SheetDefinition {
                    name: "Output stage".to_owned(),
                },
                Some(first),
            )
            .expect("a second sheet");
        catalog
            .assign_objects(catalog.revision(), second, [PROBE])
            .expect("the probe takes its assignment");
        catalog
            .set_active(first)
            .expect("the first sheet is active");
    }
    (app, PROBE)
}

/// An inspected object states which sheet holds it, by the catalog's own page
/// number and name — and says nothing at all where there is one sheet, since
/// naming it would only repeat the document.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_inspected_object_names_its_sheet_only_above_one_sheet() {
    let (mut multi, probe) = app_with_probe_on_last_sheet(2);
    let painted = painted_panel(|ui| probe_panel(ui, &mut multi.design_cx(), probe));
    assert!(
        painted.contains("Sheet 2 \u{00b7} Output stage"),
        "the row names the ordinal and the name the catalog carries: {painted}"
    );

    let (mut single, probe) = app_with_probe_on_last_sheet(1);
    let painted = painted_panel(|ui| probe_panel(ui, &mut single.design_cx(), probe));
    assert!(
        !painted.contains("Input stage"),
        "a single-sheet cell view is its sheet, so the row is absent: {painted}"
    );
}

#[test]
fn model_choices_stay_inside_the_bound_library_and_device_family() {
    let (app, id) = app_with_model_bound_instance();
    let component = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .expect("bound component");
    let choices = bound_model_choices(&app.state.model, component, "OPA189_A");
    let values = choices
        .iter()
        .map(|(value, _)| value.as_str())
        .collect::<Vec<_>>();
    assert_eq!(values, ["OPA189_A", "OPA189_B"]);
    assert_eq!(
        catalog_model_location(&app.state.model, component),
        Some(("vendor_analog".to_owned(), "OPA189_A".to_owned()))
    );
}

/// Two parts selected: the "Properties…" on the inspector's set opens the
/// form for what they share, through the command Q runs.
#[test]
fn the_set_properties_action_opens_the_shared_form() {
    use crate::feature_tests::replay::Replay;
    use egui::accesskit::Role;
    use rspice_app_state::state::{Component, ComponentType};
    use rspice_app_state::workbench::workspace::Workspace;

    let mut replay = Replay::new();
    let state = &mut replay.app.state;
    state.workbench.activate(Workspace::Design);
    state.workbench.inspector_visible = true;
    let document = state.model.schematic.document_mut_for_test();
    document.components.clear();
    for (id, x) in [(41, 0), (42, 120)] {
        document.components.push(Component::new(
            id,
            ComponentType::Resistor,
            Point::new(x, 0),
        ));
    }
    state.sync_active_schematic_to_workspace();
    let selection = &mut state.model.schematic.session.editor.selection;
    selection.select_only_component(41);
    selection.select_component(42);

    replay.click("Properties\u{2026}", Role::Button);
    replay.app.after_contribution();

    assert!(replay.app.state.design.shared_properties.open);
}

/// Two labels on one wire name one net, and the net goes by one of them.
/// Either label, selected, inspects that net with the label's own rows, as
/// KiCad shows a selected label wherever it lands; neither leaves the
/// inspector on the sheet as though nothing were selected.
#[test]
fn a_label_inspects_the_net_it_joins_whatever_its_own_text() {
    use crate::feature_tests::replay::Replay;
    use rspice_app_state::state::Tool;
    use rspice_app_state::workbench::workspace::Workspace;

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let schematic = &mut app.state.model.schematic;
    schematic.arm_tool(Tool::Wire);
    schematic.start_wire(Point::new(0, 0));
    schematic.extend_wire(Point::new(200, 0));
    schematic
        .finish_wire(|_| false)
        .expect("the wire is laid down");
    schematic.arm_tool(Tool::Select);
    let labels = [
        schematic.add_net_label(Point::new(0, 0), "A".to_owned()),
        schematic.add_net_label(Point::new(200, 0), "B".to_owned()),
    ];
    schematic.clear_undo_history();
    let mut replay = Replay::of(app);

    for label in labels {
        replay
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_net_label(label);
        let shown = replay.frames(Vec::new());
        assert!(
            shown.iter().any(|control| control.label == "Side"),
            "label {label} shows its own rows: {:?}",
            shown
                .iter()
                .map(|control| control.label.as_str())
                .collect::<Vec<_>>()
        );
    }
}

/// A probe's Save and Plot are the inspector's switches on its rows: a
/// press on Save stops each run saving the signal, as the box it replaced
/// did.
#[test]
fn a_press_on_a_probes_save_switch_stops_it_saving_the_signal() {
    use crate::feature_tests::replay::Replay;
    use egui::accesskit::Role;
    use rspice_app_state::workbench::workspace::Workspace;

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .probes
        .push(
            SchematicProbe::new(5, Point::new(10, 20), "P1", Some("V(out)".to_owned()))
                .expect("a bound probe is well formed"),
        );
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_probe(5);
    let mut replay = Replay::of(app);

    replay.click("Save", Role::CheckBox);

    let probe = &replay.app.state.model.schematic.document().probes[0];
    assert!(!probe.enabled, "the run no longer saves the signal");
}
