//! A pick another workspace armed, answered on the schematic through the
//! whole application: the next click names the net of the wire or the part
//! under it and goes back to the field's workspace; a click on nothing keeps
//! the pick, and Escape gives it up.

use super::gestures_drawn::Fixture;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::state::schematic_pick::{PickKind, PickRequest};

fn arm(fixture: &mut Fixture, kind: PickKind) {
    fixture.app.state.workbench.schematic_pick.arm(PickRequest {
        kind,
        owner: "test".to_owned(),
        field: 7,
        label: "Output".to_owned(),
        repeat: false,
        return_to: Workspace::Simulate,
    });
}

fn click(fixture: &mut Fixture, offset: egui::Vec2) {
    let at = fixture.origin + offset;
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    fixture.frame(vec![egui::Event::PointerMoved(at), button(true)], true);
    fixture.frame(vec![button(false)], true);
}

/// The names picked for the test's field.
fn picked(fixture: &mut Fixture) -> Vec<String> {
    fixture
        .app
        .state
        .workbench
        .schematic_pick
        .take_answers("test")
        .into_iter()
        .map(|answer| {
            assert_eq!(answer.field, 7, "the answer comes back to its field");
            answer.name
        })
        .collect()
}

#[test]
fn a_pick_names_the_net_of_the_clicked_wire_and_goes_back() {
    let mut fixture = Fixture::new(true);
    arm(&mut fixture, PickKind::Net);
    click(&mut fixture, egui::vec2(400.0, 300.0));
    assert!(
        fixture.app.state.workbench.schematic_pick.armed().is_some(),
        "a click on nothing keeps the pick"
    );
    assert!(picked(&mut fixture).is_empty());

    click(&mut fixture, egui::vec2(150.0, 100.0));
    let names = picked(&mut fixture);
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(!names[0].is_empty() && names[0] != "0", "{names:?}");
    assert!(fixture.app.state.workbench.schematic_pick.armed().is_none());
    assert_eq!(
        fixture.app.state.workbench.workspace,
        Workspace::Simulate,
        "the reader is taken back to the field"
    );
    assert!(
        fixture
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .wires
            .is_empty(),
        "the pick takes the click: nothing is selected"
    );
}

#[test]
fn a_pick_names_the_clicked_part() {
    let mut fixture = Fixture::new(false);
    arm(&mut fixture, PickKind::Instance);
    click(&mut fixture, egui::vec2(100.0, 100.0));
    assert_eq!(picked(&mut fixture), ["R1"]);
    assert_eq!(fixture.app.state.workbench.workspace, Workspace::Simulate);
}

#[test]
fn escape_gives_a_pick_up() {
    let mut fixture = Fixture::new(true);
    arm(&mut fixture, PickKind::Net);
    fixture.frame(
        vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        true,
    );
    assert!(fixture.app.state.workbench.schematic_pick.armed().is_none());
    assert!(picked(&mut fixture).is_empty(), "nothing is picked");
    assert_eq!(fixture.app.state.workbench.workspace, Workspace::Simulate);
}
