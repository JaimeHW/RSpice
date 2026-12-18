//! SPICE directive notes placed and edited, drawn through a whole
//! application.

use egui::accesskit::Role;
use egui::pos2;

use super::Replay;
use crate::feature_tests::replay::only;
use crate::workbench::RSpiceApp;
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_state::state::{ComponentType, DesignNoteKind, Point};
use rspice_app_state::workbench::workspace::Workspace;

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
