//! A project moved to another folder with its model files still runs: a
//! linked file is written by its path from the project's folder and read in
//! the folder the project moved to, as it is there, and a copied file runs
//! from the bytes the project keeps.

#![cfg(not(target_arch = "wasm32"))]

use std::path::PathBuf;

use crate::workbench::app_state::AppState;
use rspice_app_state::state::model_library::ModelFileChoice;
use rspice_app_state::state::{ComponentType, Point};

/// A folder of its own under the temporary folder, gone when dropped.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let folder = std::env::temp_dir().join(format!(
            "rspice-moved-project-{}-{}",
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

/// Place a diode called `name` that reads the model `model`.
fn place_diode(state: &mut AppState, name: &str, model: &str, x: i32) {
    let id = state
        .model
        .schematic
        .add_component(ComponentType::Diode, Point::new(x, 80));
    let component = state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the diode is placed");
    component.name = name.to_owned();
    component.value = model.to_owned();
}

#[test]
fn a_project_moved_to_another_folder_runs_its_linked_and_its_copied_model_file() {
    let parent = Folder::new();
    let first = parent.0.join("amp");
    std::fs::create_dir_all(first.join("models")).expect("the models folder is made");
    std::fs::write(
        first.join("models/linked.lib"),
        ".model dlinked D (IS=1e-14)\n",
    )
    .expect("the linked file is written");
    std::fs::write(
        first.join("models/copied.lib"),
        ".model dcopied D (IS=2e-14)\n",
    )
    .expect("the copied file is written");

    let mut state = AppState::default();
    let manager = &mut state.model.model_library_manager;
    manager.clear();
    let linked = manager
        .load_library_file(first.join("models/linked.lib"), None)
        .expect("the linked file reads");
    let copied = manager
        .load_library_file(first.join("models/copied.lib"), None)
        .expect("the copied file reads");
    manager
        .copy_library_into_project(&copied)
        .expect("the file is copied into the project");
    for file in [&linked, &copied] {
        state
            .model
            .sim_setup
            .model_file_choices
            .push(ModelFileChoice {
                file: file.clone(),
                enabled: true,
                sections: Vec::new(),
            });
    }
    place_diode(&mut state, "D1", "dlinked", 160);
    place_diode(&mut state, "D2", "dcopied", 320);
    assert!(state.save_project_to_path(&first.join("amp.rspiceproj")));

    let written = std::fs::read_to_string(first.join("amp.rspiceproj")).expect("the project file");
    assert!(
        written.contains(r#""root_path": "models/linked.lib""#),
        "the linked file is written by its path from the project's folder"
    );

    // The project is closed before its folder moves.
    drop(state);
    let moved = parent.0.join("moved");
    std::fs::rename(&first, &moved).expect("the project moves with its files");
    // The linked file is read as it is in its new place; the copied one is
    // not read at all.
    std::fs::write(
        moved.join("models/linked.lib"),
        ".model dlinked D (IS=3e-14)\n",
    )
    .expect("the linked file changes");
    std::fs::remove_file(moved.join("models/copied.lib")).expect("the copied file goes");

    let mut opened = AppState::default();
    assert!(opened.load_project_from_path(&moved.join("amp.rspiceproj")));
    let root = opened
        .model
        .model_library_manager
        .get_library(&linked)
        .and_then(|library| library.root_path.clone())
        .expect("the linked file is in the project");
    assert_eq!(
        root,
        std::fs::canonicalize(moved.join("models/linked.lib")).expect("the moved file")
    );

    // The model cards the run reads.
    let cards = opened
        .model
        .run_reference_model_cards()
        .expect("the moved project runs")
        .join("\n")
        .to_ascii_lowercase();
    let card = |model: &str| {
        cards
            .lines()
            .find(|line| line.starts_with(&format!(".model {model} ")))
            .unwrap_or_else(|| panic!("the run reads {model}:\n{cards}"))
            .to_owned()
    };
    assert!(
        card("dlinked").contains("3e-14"),
        "the run reads the linked file where it moved:\n{cards}"
    );
    assert!(
        card("dcopied").contains("2e-14"),
        "the run reads the copied file's kept bytes:\n{cards}"
    );
}
