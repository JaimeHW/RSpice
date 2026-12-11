//! A functional part the design keeps older text of: its row says a newer
//! model is available, Update shows the parameters the newer text changes,
//! and nothing changes until Update is pressed.

#![cfg(not(target_arch = "wasm32"))]

use super::*;
use rspice_app_models::workbench::surfaces::workspace::SourceKey;
use rspice_app_state::state::{functional_library_binding, functional_part, older_kept_text};

/// A design holding the op-amp `X1`, placed when the library gave the
/// op-amp a 100 mV offset, with the RSpice library's parts on show.
fn older_op_amp() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.model.model_library_manager.clear();
    let descriptor = functional_part("rspice.functional.opamp").expect("the op-amp ships");
    let mut binding = functional_library_binding(descriptor);
    let kept = binding
        .builtin_functional
        .as_mut()
        .and_then(|contract| contract.kept.as_mut())
        .expect("a placement keeps its text");
    kept.text = kept.text.replacen("VOS=0 ", "VOS=100m ", 1);
    kept.version = "0.0.9".to_owned();
    let mut component =
        Component::new(1, ComponentType::CellInstance, Point::origin()).with_library_cell(binding);
    component.name = "X1".to_owned();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(component);
    app.state.models.workspace.scope = SourceKey::RSpiceLibrary;
    app
}

/// Whether `X1` still keeps text the library no longer writes.
fn keeps_older_text(studio: &ModelsStudio) -> bool {
    studio
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "X1")
        .and_then(|component| component.library_cell.as_ref())
        .is_some_and(|binding| older_kept_text(binding).is_some())
}

fn paints(studio: &ModelsStudio, words: &str) -> bool {
    studio.painted.iter().any(|(text, _)| text.contains(words))
}

/// The row says a newer model is available; the sheet Update opens lists
/// the offset the newer text changes; the placement takes the newer text
/// only once Update is pressed, as one step Undo takes back.
#[test]
fn update_gives_a_placement_the_newer_text_only_when_pressed() {
    let mut studio = ModelsStudio::open(older_op_amp());
    assert!(
        paints(&studio, "Newer model available"),
        "the op-amp's row never said a newer model is available; the page announces {:#?}",
        studio.announcements()
    );
    assert!(
        keeps_older_text(&studio),
        "showing the page changed nothing"
    );

    studio.click(|label| label.starts_with("Name: Op-Amp,"));
    studio.click(|label| label == "Update\u{2026}");
    let version = format!("In RSpice {}", rspice_core::library::LIBRARY_VERSION);
    assert!(
        paints(&studio, "Changed parameters") && paints(&studio, &version),
        "the sheet never listed the changed parameters; it painted {:#?}",
        studio
            .painted
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
    );
    assert!(paints(&studio, "VOS") && paints(&studio, "100m"));
    assert!(
        keeps_older_text(&studio),
        "the sheet changed nothing by itself"
    );

    studio.click(|label| label == "Update");
    assert!(!keeps_older_text(&studio), "Update gave X1 the newer text");
    assert!(!paints(&studio, "Newer model available"));

    studio
        .app
        .state
        .undo_project_design()
        .expect("Undo succeeds")
        .expect("the update is one step of the project's history");
    assert!(keeps_older_text(&studio), "Undo took the update back");
}
