//! SPICE directive notes placed and edited, drawn through a whole
//! application.

use egui::accesskit::Role;
use egui::{Key, pos2};

use super::Replay;
use crate::feature_tests::replay::{PRIMARY, only};
use crate::workbench::RSpiceApp;
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_state::state::{ComponentType, DesignNote, DesignNoteKind, Point};
use rspice_app_state::workbench::workspace::Workspace;

/// The secondary that writes a note's analysis into the test.
const ADD_TO_TEST: &str = "Add to the test";

/// The command opens the note form on the SPICE directive kind, titled for
/// it, and the cards typed there and placed on the sheet are written into
/// the generated netlist.
#[test]
fn place_spice_directive_opens_on_its_kind_and_its_cards_join_the_netlist() {
    let mut replay = Replay::of(RSpiceApp::test_instance());
    replay.app.state.workbench.activate(Workspace::Design);
    replay
        .app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::origin());
    replay
        .app
        .execute_command_key(DesignCommand::PlaceSpiceDirective.key());

    let controls = replay.frames(Vec::new());
    only(&controls, "Place SPICE directive", Role::Dialog);
    assert_eq!(
        only(&controls, "Type", Role::ComboBox).value,
        "SPICE directive"
    );
    replay.click("Text", Role::MultilineTextInput);
    replay.type_text(".nodeset v(n1)=0.5");
    replay.click("Place", Role::Button);
    replay.press_at(pos2(720.0, 520.0));

    let notes = &replay.app.state.model.schematic.document().design_notes;
    assert_eq!(
        notes
            .iter()
            .map(|note| (note.kind, note.text.as_str()))
            .collect::<Vec<_>>(),
        [(DesignNoteKind::SpiceDirective, ".nodeset v(n1)=0.5")]
    );
    replay
        .app
        .execute_command_key(SourceCommand::GenerateNetlist.key());
    replay.frames(Vec::new());
    let generated = &replay.app.state.model.netlist_artifacts.generated_source;
    assert!(
        generated.lines().any(|line| line == ".nodeset v(n1)=0.5"),
        "{generated}"
    );
}

/// The test's transients, as (step, stop).
fn transients(replay: &Replay) -> Vec<(String, String)> {
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
    replay
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a plan")
        .instances()
        .iter()
        .filter(|instance| instance.kind() == AnalysisKind::Transient)
        .map(|instance| match instance.draft() {
            AnalysisDraft::Transient(tran) => (tran.step.clone(), tran.stop.clone()),
            _ => unreachable!("a transient's draft"),
        })
        .collect()
}

/// An analysis typed into a placed SPICE directive note through Object
/// properties is offered to the test, as placing the note offers it: Add to
/// the test writes it into the test and leaves the note the cards the
/// netlist takes, which Apply then keeps.
#[test]
fn an_analysis_typed_into_a_placed_directive_note_goes_to_the_test() {
    const NOTE: u64 = 9_201;
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    let schematic = &mut app.state.model.schematic;
    schematic.document_mut_for_test().design_notes.push(
        DesignNote::new(
            NOTE,
            Point::new(200, 200),
            DesignNoteKind::SpiceDirective,
            ".param r=1k",
        )
        .expect("a directive note"),
    );
    schematic.session.editor.selection.select_design_note(NOTE);
    let mut replay = Replay::of(app);
    let before = transients(&replay);
    replay
        .app
        .execute_command_key(DesignCommand::ObjectProperties.key());
    let controls = replay.frames(Vec::new());
    only(&controls, "Note properties", Role::Dialog);
    assert!(
        !controls.iter().any(|control| control.label == ADD_TO_TEST),
        "a note holding no analysis offers nothing to the test"
    );

    replay.click("Text", Role::MultilineTextInput);
    replay.key(Key::A, PRIMARY);
    let typed = replay.type_text(".param r=1k\n.param c=1n\n.tran 1n 1u");
    only(&typed, ADD_TO_TEST, Role::Button);
    replay.click(ADD_TO_TEST, Role::Button);

    let mut after = transients(&replay);
    assert_eq!(after.len(), before.len() + 1, "{after:?}");
    after.retain(|transient| !before.contains(transient));
    assert_eq!(after, [("1n".to_owned(), "1u".to_owned())]);
    replay.click("Apply", Role::Button);
    let note = replay
        .app
        .state
        .model
        .schematic
        .document()
        .design_notes
        .iter()
        .find(|note| note.id == NOTE)
        .expect("the note is kept");
    assert_eq!(note.text, ".param r=1k\n.param c=1n");
    assert!(!replay.app.state.design.object_properties.open);
}
