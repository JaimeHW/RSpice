//! The RSpice library's named devices in a whole application: the deck a
//! drawing makes holds a device's card, the saved project keeps its text, and
//! a project another RSpice saved runs the text it keeps until it is given
//! the newer one.

#![cfg(not(target_arch = "wasm32"))]

use std::path::PathBuf;

use crate::workbench::RSpiceApp;
use rspice_app_state::state::{ComponentType, Point};

/// A folder of its own under the temporary folder, gone when dropped.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let folder = std::env::temp_dir().join(format!(
            "rspice-library-devices-{}-{}",
            std::process::id(),
            rspice_app_state::time_compat::unix_epoch().as_nanos()
        ));
        std::fs::create_dir_all(&folder).expect("the folder is made");
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// The deck a run of the design reads.
fn deck(app: &RSpiceApp) -> String {
    rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
        &app.state.model,
    )
    .expect("the deck")
}

/// The lines of the log that speak of the project's library models.
fn said(app: &RSpiceApp) -> Vec<String> {
    (app.state.model.log_buffer.entries())
        .filter(|entry| entry.message.contains("library model"))
        .map(|entry| entry.message.to_string())
        .collect()
}

#[test]
fn a_project_keeps_the_text_of_the_devices_its_drawings_name() {
    let folder = Folder::new();
    let path = folder.0.join("switch.rspiceproj");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.model_library_manager.clear();
    for (name, x) in [("M1", 0), ("M2", 400)] {
        let schematic = &mut app.state.model.schematic;
        let id = schematic.add_component(ComponentType::Nmos, Point::new(x, 0));
        let component = (schematic.document_mut_for_test().components.iter_mut())
            .find(|component| component.id == id)
            .expect("the transistor is placed");
        component.name = name.to_owned();
        component.value = "2N7002".to_owned();
    }
    app.state.sync_active_schematic_to_workspace();

    // The device's card opens with its threshold.
    let card = rspice_core::builtin_lib::parts::named_part("2N7002").expect("the 2N7002 ships");
    let newest = (card.text.split_whitespace())
        .find(|word| word.starts_with("VDMOS("))
        .expect("the card's first word");
    let older = "VDMOS(VTO=1.75";
    let shipped = deck(&app);
    assert_eq!(shipped.matches(newest).count(), 1, "{shipped}");
    assert!(app.state.save_project_to_path(&path), "the project saves");
    let saved = std::fs::read_to_string(&path).expect("the project's file reads");
    assert!(saved.contains(newest), "the file holds the 2N7002's text");
    assert!(
        !saved.contains(".model 1N4148"),
        "and that of no device it does not use"
    );
    assert!(app.state.load_project_from_path(&path), "the project opens");
    assert_eq!(said(&app), [""; 0], "its text is this RSpice's");

    // The file as an RSpice whose 2N7002 had another threshold wrote it.
    std::fs::write(&path, saved.replace(newest, older)).expect("the file is written");
    assert!(
        app.state.load_project_from_path(&path),
        "the older project opens"
    );
    let line = format!(
        "The library model 2N7002 in this project is older than the one RSpice {} ships. The \
         project keeps its own.",
        rspice_core::library::LIBRARY_VERSION
    );
    assert_eq!(said(&app), [line]);
    assert!(deck(&app).contains(older), "it runs the text it keeps");
    assert!(
        app.state.save_project_to_path(&path),
        "the older project saves"
    );
    let kept = std::fs::read_to_string(&path).expect("the project's file reads");
    assert!(kept.contains(older), "a save keeps the older text");

    (app.state.model)
        .update_library_device("2N7002")
        .expect("the update applies");
    assert!(deck(&app).contains(newest));
    (app.state.undo_project_design())
        .expect("Undo succeeds")
        .expect("the update is one step");
    assert!(deck(&app).contains(older), "Undo gives the older text back");
    (app.state.redo_project_design())
        .expect("Redo succeeds")
        .expect("the update is one step");
    assert!(
        app.state.save_project_to_path(&path),
        "the updated project saves"
    );
    let updated = std::fs::read_to_string(&path).expect("the project's file reads");
    assert!(updated.contains(newest) && !updated.contains(older));
}
