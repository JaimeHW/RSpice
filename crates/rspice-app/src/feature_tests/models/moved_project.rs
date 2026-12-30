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

/// A vendor's file with one subcircuit RSpice cannot read joins the project
/// with the rest of its parts, and the project is saved, closed, opened and
/// run with one of them.
#[test]
fn a_project_with_a_file_one_part_of_which_cannot_be_read_is_saved_opened_and_run() {
    let folder = Folder::new();
    let vendor = folder.0.join("vendor.lib");
    std::fs::write(
        &vendor,
        ".model dgood D (IS=2e-14)\n.subckt CUT IN OUT\nR1 IN OUT 1k\n",
    )
    .expect("the vendor's file is written");
    let file = folder.0.join("amp.rspiceproj");

    let mut state = AppState::default();
    let manager = &mut state.model.model_library_manager;
    manager.clear();
    let added = manager
        .load_library_file(&vendor, None)
        .expect("the parts that can be read are added");
    manager
        .copy_library_into_project(&added)
        .expect("the file is copied into the project");
    state
        .model
        .sim_setup
        .model_file_choices
        .push(ModelFileChoice {
            file: added.clone(),
            enabled: true,
            sections: Vec::new(),
        });
    place_diode(&mut state, "D1", "dgood", 160);
    assert!(state.save_project_to_path(&file), "the project is saved");
    drop(state);

    let mut opened = AppState::default();
    assert!(opened.load_project_from_path(&file), "the project opens");
    let library = opened
        .model
        .model_library_manager
        .get_library(&added)
        .expect("the file is in the project");
    assert_eq!(
        library
            .skipped_definitions
            .iter()
            .map(|skipped| skipped.name.as_str())
            .collect::<Vec<_>>(),
        ["CUT"]
    );
    let cards = opened
        .model
        .run_reference_model_cards()
        .expect("the project runs")
        .join("\n")
        .to_ascii_lowercase();
    assert!(
        cards.contains(".model dgood ") && cards.contains("2e-14"),
        "the run reads the part:\n{cards}"
    );
}

/// Linked files not found when a project opens are said once, however many
/// there are, in one notice that offers Locate…; Locate… there asks for the
/// first of them, and the others that moved with it are offered next.
#[test]
fn linked_files_not_found_on_open_are_said_once_and_located_from_the_notice() {
    use crate::feature_tests::engineer::Engineer;
    use egui::accesskit::Role;
    use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};
    use rspice_app_state::state::notices::{NoticeKind, NoticeOffer};
    use rspice_app_workbench::ui::widgets::NotificationAction;
    use rspice_app_workbench::workbench::framework::host::Host;

    let parent = Folder::new();
    let first = parent.0.join("amp");
    std::fs::create_dir_all(first.join("models")).expect("the models folder is made");
    let mut state = AppState::default();
    state.model.model_library_manager.clear();
    let mut linked = Vec::new();
    for (name, model) in [("first.lib", "dfirst"), ("second.lib", "dsecond")] {
        let file = first.join("models").join(name);
        std::fs::write(&file, format!(".model {model} D (IS=1e-14)\n")).expect("the file writes");
        let library = state
            .model
            .model_library_manager
            .load_library_file(file, None)
            .expect("the linked file reads");
        state
            .model
            .sim_setup
            .model_file_choices
            .push(ModelFileChoice {
                file: library.clone(),
                enabled: true,
                sections: Vec::new(),
            });
        linked.push(library);
    }
    let project = first.join("amp.rspiceproj");
    assert!(state.save_project_to_path(&project));
    drop(state);
    // Both files move to another folder; the project stays.
    let away = parent.0.join("away");
    std::fs::create_dir_all(&away).expect("the folder is made");
    for name in ["first.lib", "second.lib"] {
        std::fs::rename(first.join("models").join(name), away.join(name)).expect("the file moves");
    }
    let _ = std::fs::remove_file(first.join("amp.rspiceproj.rspice.lock"));

    let mut e = Engineer::new_project("blank");
    assert!(e.replay.app.state.load_project_from_path(&project));
    // The files are looked at beside the opening, which does not wait.
    let started = std::time::Instant::now();
    while e.replay.app.state.model.follow_model_files_look() {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "the linked files are looked at"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let notices = e.replay.app.state.model.notices.take();
    let said = notices
        .iter()
        .filter(|notice| notice.title.contains("not found"))
        .collect::<Vec<_>>();
    assert_eq!(said.len(), 1, "one notice for both files: {notices:?}");
    assert_eq!(said[0].kind, NoticeKind::Error);
    assert_eq!(said[0].offer, NoticeOffer::LocateModelFile);
    assert_eq!(said[0].title, "Model files not found");
    assert!(
        said[0]
            .detail
            .starts_with("first.lib and second.lib are not where the project expects them"),
        "the notice names both files: {}",
        said[0].detail
    );
    let lines = e
        .replay
        .app
        .state
        .model
        .log_buffer
        .entries()
        .filter(|entry| entry.message.contains("first.lib") || entry.message.contains("second.lib"))
        .count();
    assert_eq!(lines, 1, "the Console says it once too");

    script_next_choice(ScriptedChoice::Chose(away.join("first.lib")));
    Host::perform_notification_action(&mut e.replay.app, NotificationAction::LocateModelFile);
    let located = |e: &Engineer, library: &str| {
        e.replay
            .app
            .state
            .model
            .model_library_manager
            .get_library(library)
            .and_then(|library| library.root_path.clone())
            .is_some_and(|root| {
                root.starts_with(std::fs::canonicalize(&away).unwrap_or_default())
                    || root.starts_with(&away)
            })
    };
    let started = std::time::Instant::now();
    while !located(&e, &linked[0]) {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "Locate\u{2026} on the notice located the first file"
        );
        e.step(Vec::new());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    e.press("Locate 1 file", Role::Button);
    // Locating the others reads them again, which takes more than a few
    // frames on a busy machine, as the first did.
    let started = std::time::Instant::now();
    while !located(&e, &linked[1]) {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "the file that moved with it is located too"
        );
        e.step(Vec::new());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
