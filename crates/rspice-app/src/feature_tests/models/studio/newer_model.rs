//! A functional part the design keeps older text of: its row says a newer
//! model is available, Update shows the parameters the newer text changes,
//! and nothing changes until Update is pressed. A newer part with other pins
//! is never rebound in place.

#![cfg(not(target_arch = "wasm32"))]

use super::*;
use rspice_app_models::workbench::surfaces::workspace::SourceKey;
use rspice_app_state::state::{
    FunctionalPartDescriptor, LibraryCellInstance, PortSpec, functional_library_binding,
    functional_part, older_kept_text,
};

fn op_amp() -> &'static FunctionalPartDescriptor {
    functional_part("rspice.functional.opamp").expect("the op-amp ships")
}

/// A design holding a placement of the op-amp under each of `names`, setting
/// `params`, bound as `older` leaves this build's binding of it, with the
/// RSpice library's parts on show.
fn design_keeping(
    names: &[&str],
    params: &str,
    older: impl Fn(&mut LibraryCellInstance),
) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.model.model_library_manager.clear();
    for (index, name) in names.iter().enumerate() {
        let mut binding = functional_library_binding(op_amp());
        older(&mut binding);
        let mut component = Component::new(
            index as u64 + 1,
            ComponentType::CellInstance,
            Point::new(400 * index as i32, 0),
        )
        .with_library_cell(binding);
        component.name = (*name).to_owned();
        component.params = params.to_owned();
        app.state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(component);
    }
    app.state.models.workspace.scope = SourceKey::RSpiceLibrary;
    app
}

/// The text `binding` keeps, as RSpice 0.0.9 wrote it after `edit`.
fn keep_older(binding: &mut LibraryCellInstance, edit: impl FnOnce(&str) -> String) {
    let kept = binding
        .builtin_functional
        .as_mut()
        .and_then(|contract| contract.kept.as_mut())
        .expect("a placement keeps its text");
    kept.text = edit(&kept.text);
    kept.version = "0.0.9".to_owned();
}

/// A design holding the op-amp `X1`, placed when the library gave the
/// op-amp a 100 mV offset.
fn older_op_amp() -> RSpiceApp {
    design_keeping(&["X1"], "", |binding| {
        keep_older(binding, |text| text.replacen("VOS=0 ", "VOS=100m ", 1));
    })
}

/// The placement `name` of the design.
fn placement(studio: &ModelsStudio, name: &str) -> Component {
    studio
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("the design holds {name}"))
}

/// Whether `X1` still keeps text the library no longer writes.
fn keeps_older_text(studio: &ModelsStudio) -> bool {
    placement(studio, "X1")
        .library_cell
        .as_ref()
        .is_some_and(|binding| older_kept_text(binding).is_some())
}

fn paints(studio: &ModelsStudio, words: &str) -> bool {
    studio.painted.iter().any(|(text, _)| text.contains(words))
}

fn painted(studio: &ModelsStudio) -> Vec<&str> {
    studio
        .painted
        .iter()
        .map(|(text, _)| text.as_str())
        .collect()
}

/// Open the op-amp's Update sheet from its row.
fn open_update(studio: &mut ModelsStudio) {
    assert!(
        paints(studio, "Newer model available"),
        "the op-amp's row never said a newer model is available; the page announces {:#?}",
        studio.announcements()
    );
    studio.click(|label| label.starts_with("Name: Op-Amp,"));
    studio.click(|label| label == "Update\u{2026}");
}

/// The row says a newer model is available; the sheet Update opens lists
/// the offset the newer text changes; the placement takes the newer text
/// only once Update is pressed, as one step Undo takes back.
#[test]
fn update_gives_a_placement_the_newer_text_only_when_pressed() {
    let mut studio = ModelsStudio::open(older_op_amp());
    assert!(
        keeps_older_text(&studio),
        "showing the page changed nothing"
    );

    open_update(&mut studio);
    let version = format!("In RSpice {}", rspice_core::library::LIBRARY_VERSION);
    assert!(
        paints(&studio, "Changed parameters") && paints(&studio, &version),
        "the sheet never listed the changed parameters; it painted {:#?}",
        painted(&studio)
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

/// Placements keeping an op-amp with no V- pin: the row still offers the
/// newer model, but its sheet names the pin the newer op-amp adds, says to
/// place the new part, and offers no Update; closing it changes nothing.
#[test]
fn a_newer_part_with_other_pins_is_never_rebound_in_place() {
    let app = design_keeping(&["X2", "X1"], "", |binding| {
        let ports = op_amp()
            .pins
            .iter()
            .filter(|pin| pin.name != "V-")
            .map(|pin| PortSpec {
                name: pin.name.to_owned(),
                direction: pin.direction,
            })
            .collect::<Vec<_>>();
        binding.bind_interface(&ports);
        keep_older(binding, |text| {
            text.replacen(" VN OUT\n", " OUT\n", 1)
                .replace(" VN ", " 0 ")
        });
    });
    let mut studio = ModelsStudio::open(app);
    open_update(&mut studio);
    let sentence = format!(
        "The Op-Amp in RSpice {} has a pin named VN that X1 and X2 do not have. To use the new \
         Op-Amp, replace X1 and X2 with it and wire its VN pin.",
        rspice_core::library::LIBRARY_VERSION
    );
    assert!(
        paints(&studio, &sentence),
        "the sheet never named the pin the newer op-amp adds; it painted {:#?}",
        painted(&studio)
    );
    assert!(
        !studio.announces(|label| label == "Update"),
        "a part whose pins changed was offered an update in place; the page announces {:#?}",
        studio.announcements()
    );

    studio.click(|label| label == "Close");
    assert!(!paints(&studio, &sentence), "Close closed the sheet");
    assert!(
        keeps_older_text(&studio),
        "closing the sheet changed nothing"
    );
    assert!(paints(&studio, "Newer model available"));
}

/// An op-amp placed when it called its quiescent current ISUP, with the
/// pins this build's has: the sheet lists the parameter the newer op-amp
/// drops and the one it adds, and Update binds the placement as this build
/// places the op-amp, taking off the value of the parameter it no longer
/// has, as one step Undo takes back.
#[test]
fn a_newer_part_with_other_parameters_updates_and_lists_them() {
    let app = design_keeping(&["X1"], "AVOL=1Meg ISUP=2m", |binding| {
        for name in &mut binding.parameter_order {
            if name == "IQ" {
                *name = "ISUP".to_owned();
            }
        }
        keep_older(binding, |text| {
            text.replacen("IQ=1m", "ISUP=1m", 1)
                .replace("{IQ}", "{ISUP}")
        });
    });
    let mut studio = ModelsStudio::open(app);
    let before = placement(&studio, "X1");
    open_update(&mut studio);
    assert!(
        paints(&studio, "ISUP") && paints(&studio, "IQ") && paints(&studio, "1m"),
        "the sheet never listed the parameters the newer op-amp drops and adds; it painted {:#?}",
        painted(&studio)
    );

    studio.click(|label| label == "Update");
    let after = placement(&studio, "X1");
    assert_eq!(
        after.library_cell,
        Some(functional_library_binding(op_amp())),
        "Update bound X1 as this build places the op-amp"
    );
    assert_eq!(after.params, "AVOL=1Meg");

    studio
        .app
        .state
        .undo_project_design()
        .expect("Undo succeeds")
        .expect("the update is one step of the project's history");
    assert_eq!(
        placement(&studio, "X1"),
        before,
        "Undo took the update back"
    );
}
