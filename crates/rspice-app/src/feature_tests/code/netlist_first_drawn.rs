//! The netlist-first surface drawn through a whole application.

use super::netlist_first::netlist_first_app;
use crate::feature_tests::replay::{Control, Replay};
use crate::workbench::{AppState, RSpiceApp};
use rspice_app_code::workbench::app::dialogs::library::new_veriloga_device::{
    PortDraft, open_new_veriloga_device_form_in,
};
use rspice_app_code::workbench::code::netlist_first::deck_facts;
use rspice_app_code::workbench::documents::netlist_document::root_deck_source_index_now;
use rspice_app_state::state::{ComponentType, Point, PortDirection};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;

/// Whether the page says that the project has no schematic: it offers to
/// make one.
fn says_no_schematic(controls: &[Control]) -> bool {
    let mut labels = controls.iter().map(|control| control.label.as_str());
    labels.any(|label| label == "Create schematic\u{2026}")
}

/// Draw on the sheet in front, then select everything and delete it.
fn draw_and_empty(replay: &mut Replay) {
    replay.app.state.workbench.activate(Workspace::Design);
    let schematic = &mut replay.app.state.model.schematic;
    schematic.add_component(ComponentType::Resistor, Point::new(0, 0));
    replay.frames(Vec::new());
    replay.app.execute_command_key(ids::SELECT_ALL);
    replay.app.execute_command_key(ids::DELETE);
    let document = replay.app.state.model.schematic.document();
    assert!(document.components.is_empty());
}

/// A sheet that was drawn on stays a sheet when everything on it is deleted,
/// whether the deck was opened into the sheet's project or the project was
/// made around the deck, and it is one when the session opens again.
#[test]
fn an_emptied_sheet_stays_a_sheet_beside_a_deck() {
    let mut own = RSpiceApp::test_instance();
    own.state.open_project_session();
    let deck = "V1 out 0 1\n.op\n.end\n".to_owned();
    assert!(own.state.open_test_deck(deck, None, "n1n.cir"));
    for app in [own, netlist_first_app()] {
        let mut replay = Replay::of(app);
        draw_and_empty(&mut replay);
        let controls = replay.frames(Vec::new());
        assert!(!says_no_schematic(&controls));

        let session = serde_json::to_string(&replay.app.state).expect("the session is written");
        let again: AppState = serde_json::from_str(&session).expect("the session is read");
        assert!(!again.is_netlist_first_without_schematic());
    }
}

/// A Verilog-A module in front shows in a project made around a deck, and
/// opening the empty schematic shows a sheet to draw on.
#[test]
fn a_veriloga_module_and_a_schematic_opened_show_beside_a_deck() {
    let mut app = netlist_first_app();
    let top = app.state.model.workspace.content.active_view.clone();
    let form = &mut app.state.code.new_veriloga_device;
    open_new_veriloga_device_form_in(&app.state.model, form);
    form.name = "vres".to_owned();
    form.ports = vec![
        PortDraft::new("p", PortDirection::InOut),
        PortDraft::new("n", PortDirection::InOut),
    ];
    let module = app
        .commit_new_veriloga_device()
        .expect("the device is made");
    app.state.workbench.activate(Workspace::Netlist);
    let mut replay = Replay::of(app);
    replay.app.state.workbench.activate(Workspace::Design);

    let controls = replay.frames(Vec::new());
    let content = &replay.app.state.model.workspace.content;
    assert_eq!(content.active_view, module);
    assert!(!says_no_schematic(&controls));
    assert!(
        controls.iter().any(|control| control.label == "Compile"),
        "the module's page has its Compile: {:?}",
        controls.iter().map(|row| &row.label).collect::<Vec<_>>()
    );

    replay.app.state.open_workspace_view(top);
    let controls = replay.frames(Vec::new());
    assert!(!says_no_schematic(&controls));
    assert!(!replay.app.state.is_netlist_first_without_schematic());
}

#[test]
fn imported_deck_with_only_the_pristine_bootstrap_buffer_is_netlist_first() {
    let mut app = RSpiceApp::test_instance();
    assert!(
        app.state
            .open_test_deck("V1 out 0 1\n.op\n.end\n".to_owned(), None, "front_end.sp")
    );

    assert!(app.state.is_netlist_first_without_schematic());

    app.state.model.schematic.add_component(
        rspice_app_state::state::ComponentType::Resistor,
        rspice_app_state::state::Point::new(0, 0),
    );
    assert!(!app.state.is_netlist_first_without_schematic());
}

#[test]
fn deck_facts_read_the_live_document_rather_than_placeholders() {
    let mut app = netlist_first_app();
    let index = root_deck_source_index_now(&app.state.model, &mut app.state.code.netlist);
    let facts = deck_facts(
        &app.state.model,
        &app.state.code.netlist,
        &index,
        app.state.workbench.messages(),
    );

    assert!(facts.name.contains("front_end"), "name: {}", facts.name);
    assert_eq!(facts.lines, 13);
    // V1, R1, C1, M1 at the top level and E1 inside the subcircuit.
    assert_eq!(facts.devices, 5);
    // .tran and .op.
    assert_eq!(facts.analyses, 2);
    assert_eq!(facts.models, 1);
    assert_eq!(facts.subcircuits, 1);
    assert_eq!(facts.dependencies, 0);
}
