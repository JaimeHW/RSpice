//! Save writes a model where it is kept. A subcircuit copied into the
//! project is kept there as its text. A part of a model file the project
//! links is written into that file on disk, and a part of a file copied into
//! the project into the project's copy: only the part's own lines change,
//! every other byte of the file staying as it was. A linked file that
//! changed on disk after the project read it is not written over.

#![cfg(not(target_arch = "wasm32"))]

use super::saving::Folder;
use super::*;
use crate::workbench::commands::vocabulary::ShellCommand;
use rspice_app_models::workbench::surfaces::workspace::{EditSave, save_edit};
use rspice_app_project::workbench::project::commands::ProjectCommand;
use rspice_app_services::services::recent_files::RecentKind;
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    ProjectCloseDestination, canonical_native_path,
};
use rspice_app_state::state::TextSnapshot;
use rspice_app_state::state::model_library::ModelSourceAuthority;
use rspice_app_state::workbench::app_state::model::UnsavedModelEdit;
use rspice_app_workbench::workbench::app::dialogs::{
    confirmation::ConfirmationHost, confirmation_state::ConfirmationResponse,
};
use rspice_app_workbench::workbench::framework::command_registry::ids;

/// A project linking the model file `name` in `folder`, written as `bytes`,
/// with a transistor `M1` reading the card `nch`. Returns the app and the
/// name the project gives the file.
fn linked_project(folder: &std::path::Path, name: &str, bytes: &[u8]) -> (RSpiceApp, String) {
    let path = folder.join(name);
    std::fs::write(&path, bytes).expect("the model file is written");
    let mut app = RSpiceApp::test_instance();
    let manager = &mut app.state.model.model_library_manager;
    manager.clear();
    let library = manager
        .load_library_file(&path, None)
        .expect("the model file reads");
    let mut component = Component::new(1, ComponentType::Nmos, Point::origin());
    component.name = "M1".to_owned();
    component.params = "model=nch".to_owned();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(component);
    app.state.open_project_session();
    (app, library)
}

/// A saved project linking `alpha.lib` in its own folder, with that file's
/// card `nch` changed in the editor and not saved.
fn editing_a_linked_model() -> (Folder, RSpiceApp) {
    let folder = Folder::new();
    let (mut app, _) = linked_project(
        &folder.0,
        "alpha.lib",
        b"* alpha process\n.model nch NMOS (LEVEL=1 VTO=0.7)\n",
    );
    assert!(
        app.state
            .save_project_to_path(&folder.0.join("alpha.rspiceproj"))
    );
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: nch,"));
    studio.click(|label| label == "Edit");
    type_text(&mut studio, ".model nch NMOS (LEVEL=1 VTO=0.55)");
    (folder, studio.app)
}

/// The file the open project is saved in.
fn project_file(app: &RSpiceApp) -> Option<PathBuf> {
    canonical_native_path(&app.state.platform)
}

/// Type `text` over the model being edited.
fn type_text(studio: &mut ModelsStudio, text: &str) {
    studio
        .app
        .state
        .models
        .workspace
        .editing
        .as_mut()
        .expect("a model is being edited")
        .text = TextSnapshot::from(text.to_owned());
    studio.pass(Vec::new());
}

/// What the status line says.
fn said(studio: &ModelsStudio) -> String {
    studio
        .app
        .state
        .workbench
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.trim_end_matches('\u{a0}').to_owned())
        .unwrap_or_default()
}

fn saved_cleanly(studio: &ModelsStudio) -> bool {
    studio
        .app
        .state
        .models
        .workspace
        .editing
        .as_ref()
        .is_some_and(|edit| !edit.new && !edit.unsaved())
}

/// A subcircuit of a model file, copied into the project and saved, is one
/// of the project's own models, kept as the text it was saved as; saved
/// again it is the next revision of the same model; Undo takes each save
/// back; and the project opened again has it as saved. The file it was
/// copied from is as it was.
#[test]
fn a_subcircuit_copied_into_the_project_is_kept_there_as_its_text() {
    let folder = Folder::new();
    let amps = "* amps\n.subckt amp in out\nR1 in out 1k\n.ends amp\n";
    let (app, _) = linked_project(&folder.0, "amps.lib", amps.as_bytes());
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: amp,"));
    studio.click(|label| label == "Edit a copy in this project");
    type_text(&mut studio, ".subckt amp in out\nR1 in out 2k\n.ends amp");
    studio.click(|label| label == "Save");
    assert_eq!(
        said(&studio),
        "Saved amp in the project's own models. Undo takes the save back."
    );
    assert!(saved_cleanly(&studio), "the subcircuit is saved");
    let kept = |studio: &ModelsStudio| {
        let library = studio
            .app
            .state
            .model
            .model_library_manager
            .get_library("amp project")?;
        assert!(library.source_authority.is_project_owned());
        assert!(library.subcircuits.contains_key("amp"));
        assert!(library.models.is_empty(), "a subcircuit is no card");
        Some(String::from_utf8_lossy(&library.source_contents[0].bytes).into_owned())
    };
    assert_eq!(
        kept(&studio).as_deref(),
        Some(".subckt amp in out\nR1 in out 2k\n.ends amp\n"),
        "the project keeps the text as saved"
    );
    studio.app.execute_command_key(ids::UNDO);
    assert_eq!(kept(&studio), None, "Undo takes the save back");
    studio.app.execute_command_key(ids::REDO);
    assert_eq!(
        kept(&studio).as_deref(),
        Some(".subckt amp in out\nR1 in out 2k\n.ends amp\n"),
        "and Redo puts it back"
    );

    type_text(
        &mut studio,
        "* a lighter load\n.subckt amp in out\nR1 in out 3k\n.ends amp",
    );
    studio.click(|label| label == "Save");
    assert!(saved_cleanly(&studio), "the second save: {}", said(&studio));
    assert_eq!(
        kept(&studio).as_deref(),
        Some("* a lighter load\n.subckt amp in out\nR1 in out 3k\n.ends amp\n")
    );
    let revision = |studio: &ModelsStudio| {
        studio
            .app
            .state
            .model
            .model_library_manager
            .get_library("amp project")
            .and_then(|library| library.project_source_revision())
            .map(|revision| revision.get())
    };
    assert_eq!(revision(&studio), Some(2), "one model, revised");
    assert_eq!(
        std::fs::read_to_string(folder.0.join("amps.lib")).expect("the file copied from"),
        amps,
        "the file copied from is as it was"
    );

    studio.app.execute_command_key(ids::UNDO);
    assert_eq!(
        revision(&studio),
        Some(1),
        "Undo takes the second save back"
    );
    studio.app.execute_command_key(ids::REDO);
    assert_eq!(revision(&studio), Some(2), "and Redo puts it back");

    let path = folder.0.join("amps.rspiceproj");
    assert!(studio.app.state.save_project_to_path(&path));
    let mut opened = RSpiceApp::test_instance();
    assert!(opened.state.load_project_from_path(&path));
    let reopened = ModelsStudio::open(opened);
    assert_eq!(
        kept(&reopened).as_deref(),
        Some("* a lighter load\n.subckt amp in out\nR1 in out 3k\n.ends amp\n"),
        "the project opened again keeps the subcircuit as saved"
    );
}

/// Edit on a part of a model file the project links, then Save, writes the
/// part into that file: its own lines take the new text, with the line
/// ending they had, and every other byte of the file stays as it was. The
/// run reads the part as saved, and a second Save goes on from the first.
#[test]
fn a_part_saved_in_a_linked_file_changes_only_its_own_lines() {
    let folder = Folder::new();
    let file = b"* alpha process\r\n.model nch NMOS (LEVEL=1 VTO=0.7)\r\n\n.model pch PMOS (LEVEL=1 VTO=-0.7)";
    let (app, _) = linked_project(&folder.0, "alpha.lib", file);
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: nch,"));
    studio.click(|label| label == "Edit");
    let edit = studio.app.state.models.workspace.editing.as_ref();
    assert!(
        edit.is_some_and(|edit| !edit.new && !edit.read_only),
        "the part opens where it is, to be written there"
    );
    type_text(&mut studio, ".model nch NMOS (LEVEL=1\n+ VTO=0.55)");
    studio.click(|label| label == "Save");
    assert_eq!(said(&studio), "Saved nch in alpha.lib.");
    assert!(saved_cleanly(&studio), "nothing is left to save");
    assert_eq!(
        std::fs::read(folder.0.join("alpha.lib")).expect("the file reads"),
        b"* alpha process\r\n.model nch NMOS (LEVEL=1\r\n+ VTO=0.55)\r\n\n.model pch PMOS (LEVEL=1 VTO=-0.7)",
        "only the part's own lines changed"
    );
    let cards = studio
        .app
        .state
        .model
        .run_reference_model_cards()
        .expect("the project runs")
        .join("\n");
    assert!(
        cards.contains("0.55"),
        "the run reads nch as saved: {cards}"
    );

    // A program that has the file open while it is saved reads the version
    // it opened to its end: the file is replaced whole, never written over.
    let mut reader = std::fs::File::open(folder.0.join("alpha.lib")).expect("the file opens");
    let before = std::fs::read(folder.0.join("alpha.lib")).expect("the file reads");
    type_text(&mut studio, ".model nch NMOS (LEVEL=1 VTO=0.5)");
    studio.click(|label| label == "Save");
    assert_eq!(said(&studio), "Saved nch in alpha.lib.");
    let mut read = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut read).expect("the open file reads");
    assert_eq!(read, before);
    assert_eq!(
        std::fs::read(folder.0.join("alpha.lib")).expect("the file reads"),
        b"* alpha process\r\n.model nch NMOS (LEVEL=1 VTO=0.5)\r\n\n.model pch PMOS (LEVEL=1 VTO=-0.7)",
        "the second save writes over the first"
    );
}

/// A card of the Predictive Technology Model, whose parameter lines follow
/// blank lines, opens whole and is saved whole: in place, only the line
/// typed over changes, and a copy in the project has every parameter of the
/// card it was made from.
#[test]
fn a_card_with_blank_lines_inside_it_is_opened_and_saved_whole() {
    let folder = Folder::new();
    let file = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/iscas85/technology/45nm_HP.pm"
    ))
    .expect("the technology file");
    let (app, library) = linked_project(&folder.0, "ptm.lib", file.as_bytes());
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: nmos,"));
    studio.click(|label| label == "Edit");
    let opened = |studio: &ModelsStudio| {
        let edit = studio.app.state.models.workspace.editing.as_ref();
        edit.expect("a model is being edited").text.to_string()
    };
    let (was, now) = ("+vth0    = 0.46893", "+vth0    = 0.5    ");
    let text = opened(&studio);
    assert_eq!(text.matches(was).count(), 1, "{text}");
    type_text(&mut studio, &text.replace(was, now));
    studio.click(|label| label == "Save");
    assert_eq!(said(&studio), "Saved nmos in ptm.lib.");
    assert_eq!(
        std::fs::read_to_string(folder.0.join("ptm.lib")).expect("the file reads"),
        file.replacen(was, now, 1)
    );

    studio.click(|label| label == "Parts");
    studio.click(|label| label.starts_with("Name: pmos,"));
    studio.click(|label| label == "Edit a copy in this project");
    studio.click(|label| label == "Save");
    assert!(saved_cleanly(&studio), "{}", said(&studio));
    let manager = &studio.app.state.model.model_library_manager;
    let parameters = |library: &str| {
        &manager.get_library(library).expect("the library").models["pmos"].parameters
    };
    assert!(parameters(&library).len() > 100);
    assert_eq!(parameters("pmos project"), parameters(&library));
}

/// A part of a file of UTF-16 text is saved in the file, which stays UTF-16:
/// the library and every other program that reads it still can.
#[test]
fn a_part_of_a_utf_16_file_is_saved_in_the_file_as_utf_16() {
    let folder = Folder::new();
    let wide = |text: &str| {
        text.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>()
    };
    let (app, library) = linked_project(
        &folder.0,
        "wide.lib",
        &wide("* wide\r\n.model nch NMOS (LEVEL=1 VTO=0.7)\r\n"),
    );
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: nch,"));
    studio.click(|label| label == "Edit");
    type_text(&mut studio, ".model nch NMOS (LEVEL=1 VTO=0.5)");
    studio.click(|label| label == "Save");
    assert!(saved_cleanly(&studio), "{}", said(&studio));
    let manager = &studio.app.state.model.model_library_manager;
    let models = &manager.get_library(&library).expect("the library").models;
    assert_eq!(models["nch"].parameters["vto"], 0.5);
    assert_eq!(
        std::fs::read(folder.0.join("wide.lib")).expect("the file reads"),
        wide("* wide\r\n.model nch NMOS (LEVEL=1 VTO=0.5)\r\n")
    );
}

/// A linked file written after the project read it is not written over:
/// Save says so, the file keeps what was written there, and the edit keeps
/// its changes.
#[test]
fn a_linked_file_changed_on_disk_is_not_written_over() {
    let folder = Folder::new();
    let (app, _) = linked_project(
        &folder.0,
        "alpha.lib",
        b"* alpha process\n.model nch NMOS (LEVEL=1 VTO=0.7)\n",
    );
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: nch,"));
    studio.click(|label| label == "Edit");
    type_text(&mut studio, ".model nch NMOS (LEVEL=1 VTO=0.55)");
    let elsewhere = "* alpha process, revised by the vendor\n.model nch NMOS (LEVEL=1 VTO=0.65)\n";
    std::fs::write(folder.0.join("alpha.lib"), elsewhere).expect("the file is written");
    studio.click(|label| label == "Save");
    assert_eq!(
        studio.app.state.raised_notices(),
        [(
            "Model not saved".to_owned(),
            "alpha.lib changed on disk after the project read it. Read it again with Reload \
             model file, then save the model."
                .to_owned()
        )],
        "the refusal stays in the corner, with why, until it is dismissed"
    );
    assert_eq!(
        std::fs::read_to_string(folder.0.join("alpha.lib")).expect("the file reads"),
        elsewhere,
        "the file keeps what was written there"
    );
    let edit = studio.app.state.models.workspace.editing.as_ref();
    assert!(
        edit.is_some_and(
            |edit| edit.unsaved() && edit.text.equals_str(".model nch NMOS (LEVEL=1 VTO=0.55)")
        ),
        "the edit keeps its changes"
    );
}

/// Save chosen in the question asked before the project is left saves the
/// model being edited with everything else, as Save in the menu does: before
/// exiting, before the project closes, and before a new or another project
/// opens.
#[test]
fn a_save_chosen_before_leaving_the_project_saves_the_model_being_edited() {
    for leaving in ["exit", "close", "new", "recent"] {
        let (folder, mut app) = editing_a_linked_model();
        let project = folder.0.join("alpha.rspiceproj");
        match leaving {
            "exit" => app.execute_command_key(ShellCommand::Exit.key()),
            "close" => app.execute_command_key(ProjectCommand::CloseProject.key()),
            "new" => app.execute_command_key(ProjectCommand::NewProject.key()),
            _ => {
                let other = folder.0.join("other.rspiceproj");
                let mut another = RSpiceApp::test_instance();
                another.state.open_project_session();
                assert!(another.state.save_project_to_path(&other));
                app.state.remember_recent_file(RecentKind::Project, &other);
                let recent = app.state.platform.recent_files[0].clone();
                assert_eq!(recent.path, other);
                app.open_recent_file(recent);
            }
        }
        if leaving == "close" {
            assert!(app.state.workbench.project_review_dialog.request.is_some());
            app.close_project_after_save(ProjectCloseDestination::EmptyWorkbench);
        } else {
            assert!(
                app.state.workbench.confirmation_dialog.visible,
                "{leaving} asks first"
            );
            app.answer_confirmation(ConfirmationResponse::Yes);
        }

        assert_eq!(
            std::fs::read_to_string(folder.0.join("alpha.lib")).expect("the file reads"),
            "* alpha process\n.model nch NMOS (LEVEL=1 VTO=0.55)\n",
            "{leaving} left the edited model behind"
        );
        let left = match leaving {
            "exit" => app.state.shell.exit_requested,
            "close" => !app.state.platform.project_lifecycle.is_open(),
            "new" => app.state.project.new_project.open,
            _ => project_file(&app).is_some_and(|open| open != project),
        };
        assert!(left, "{leaving} goes on once everything is saved");
    }
}

/// A model that cannot be saved keeps the reader in the project: Save saves
/// the rest, says why the model was not saved, and nothing that waited on
/// the save goes on.
#[test]
fn a_model_that_cannot_be_saved_keeps_its_project_open() {
    for leaving in ["exit", "close"] {
        let (folder, mut app) = editing_a_linked_model();
        let elsewhere = "* revised by the vendor\n.model nch NMOS (LEVEL=1 VTO=0.65)\n";
        std::fs::write(folder.0.join("alpha.lib"), elsewhere).expect("the file is written");
        if leaving == "exit" {
            app.execute_command_key(ShellCommand::Exit.key());
            app.answer_confirmation(ConfirmationResponse::Yes);
        } else {
            app.execute_command_key(ProjectCommand::CloseProject.key());
            app.close_project_after_save(ProjectCloseDestination::EmptyWorkbench);
        }

        assert!(!app.state.shell.exit_requested, "{leaving}");
        assert!(app.state.platform.project_lifecycle.is_open(), "{leaving}");
        assert!(
            app.state
                .raised_notices()
                .iter()
                .any(|(title, _)| title == "Model not saved"),
            "{leaving} says the model was not saved"
        );
        assert_eq!(
            std::fs::read_to_string(folder.0.join("alpha.lib")).expect("the file reads"),
            elsewhere
        );
        assert!(
            app.state
                .models
                .workspace
                .editing
                .as_ref()
                .is_some_and(|edit| edit.unsaved()),
            "{leaving} keeps the edit"
        );
    }
}

/// The text of a model file too large to be read again within a frame, whose
/// card `nch` has the threshold `vto`.
fn large_file(vto: &str) -> String {
    let remark = "* measured on wafer 7, lot 12, at 27 degrees\n".repeat(2000);
    format!("{remark}.model nch NMOS (LEVEL=1 VTO={vto})\n{remark}")
}

/// A saved project linking the large file `alpha.lib`, with its card `nch`
/// changed in the editor to the threshold 0.55 and not saved.
fn editing_a_large_model_file() -> (Folder, ModelsStudio) {
    let folder = Folder::new();
    let (mut app, _) = linked_project(&folder.0, "alpha.lib", large_file("0.7").as_bytes());
    let project = folder.0.join("alpha.rspiceproj");
    assert!(app.state.save_project_to_path(&project));
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: nch,"));
    studio.click(|label| label == "Edit");
    type_text(&mut studio, ".model nch NMOS (LEVEL=1 VTO=0.55)");
    (folder, studio)
}

/// Draw frames until the save under way has ended.
fn save_ends(studio: &mut ModelsStudio) {
    let from = std::time::Instant::now();
    while studio.app.state.models.workspace.is_saving() || studio.app.state.save_is_running() {
        assert!(from.elapsed().as_secs() < 120, "the save never ended");
        std::thread::sleep(std::time::Duration::from_millis(2));
        // The application takes a save that has ended before it draws.
        let app = &mut studio.app;
        let _ = (studio.ctx).run_headless(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx().clone();
            app.prepare_frame(&ctx);
        });
        studio.pass(Vec::new());
    }
}

fn begin_save(studio: &mut ModelsStudio) {
    let state = &mut studio.app.state;
    let models = &mut state.models.workspace;
    let begun = save_edit(models, &mut state.model, &state.platform);
    assert_eq!(begun, Ok(EditSave::Reading));
}

/// A part of a large model file is saved without the window waiting for the
/// file to be read again: the model can be edited meanwhile, which the save
/// leaves unsaved, and the project closes only once both are saved.
#[test]
fn a_part_of_a_large_model_file_is_saved_while_the_window_goes_on() {
    let (folder, mut studio) = editing_a_large_model_file();
    let file = || std::fs::read_to_string(folder.0.join("alpha.lib")).expect("the file reads");
    begin_save(&mut studio);
    assert_eq!(file(), large_file("0.7"), "nothing is written yet");
    type_text(&mut studio, ".model nch NMOS (LEVEL=1 VTO=0.61)");
    save_ends(&mut studio);
    assert_eq!(said(&studio), "Saved nch in alpha.lib.");
    assert!(file() == large_file("0.55"), "the model is saved as it was");
    let edit = studio.app.state.models.workspace.editing.as_ref();
    let newer = ".model nch NMOS (LEVEL=1 VTO=0.61)";
    assert!(edit.is_some_and(|edit| edit.unsaved() && edit.text.equals_str(newer)));

    let app = &mut studio.app;
    app.execute_command_key(ProjectCommand::CloseProject.key());
    app.close_project_after_save(ProjectCloseDestination::EmptyWorkbench);
    assert!(app.state.platform.project_lifecycle.is_open(), "it waits");
    save_ends(&mut studio);
    studio.pass(Vec::new());
    assert!(file() == large_file("0.61"), "the newer model is saved too");
    assert!(!studio.app.state.platform.project_lifecycle.is_open());
}

/// A model file taken out of the project while a model of it is being saved
/// is not written, and the model keeps its changes.
#[test]
fn a_model_whose_file_left_the_project_meanwhile_is_not_saved() {
    let (folder, mut studio) = editing_a_large_model_file();
    begin_save(&mut studio);
    let model = &mut studio.app.state.model;
    let library = model.model_library_manager.libraries_sorted()[0]
        .name
        .clone();
    model
        .remove_model_file(&library)
        .expect("the file leaves the project");
    save_ends(&mut studio);
    let notices = studio.app.state.raised_notices();
    assert!(
        notices.iter().any(|(title, _)| title == "Model not saved"),
        "{notices:?}"
    );
    let file = std::fs::read_to_string(folder.0.join("alpha.lib"));
    assert!(file.expect("the file reads") == large_file("0.7"));
    let edit = studio.app.state.models.workspace.editing.as_ref();
    assert!(edit.is_some_and(|edit| edit.unsaved()));
}

/// A linked file marked read-only is left as it is, and Save says why.
#[test]
fn a_linked_file_marked_read_only_is_not_replaced() {
    let folder = Folder::new();
    let file = "* alpha process\n.model nch NMOS (LEVEL=1 VTO=0.7)\n";
    let (app, _) = linked_project(&folder.0, "alpha.lib", file.as_bytes());
    let path = folder.0.join("alpha.lib");
    let mut permissions = std::fs::metadata(&path).expect("metadata").permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions.clone()).expect("the file is marked");
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: nch,"));
    studio.click(|label| label == "Edit");
    type_text(&mut studio, ".model nch NMOS (LEVEL=1 VTO=0.55)");
    studio.click(|label| label == "Save");
    assert_eq!(
        studio.app.state.raised_notices(),
        [(
            "Model not saved".to_owned(),
            "alpha.lib is marked read-only, so the model was not saved into it.".to_owned()
        )]
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file reads"),
        file
    );
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&path, permissions).expect("the mark is taken off");
}

/// A part of a model file copied into the project is saved into the
/// project's copy, never into the file it was copied from, and Undo takes
/// the save back.
#[test]
fn a_part_of_a_copied_file_is_saved_into_the_copy_and_undo_takes_it_back() {
    let folder = Folder::new();
    let file =
        "* alpha process\n.model nch NMOS (LEVEL=1 VTO=0.7)\n.model pch PMOS (LEVEL=1 VTO=-0.7)\n";
    let (mut app, library) = linked_project(&folder.0, "alpha.lib", file.as_bytes());
    app.state
        .model
        .copy_model_file_into_project(&library)
        .expect("the file is copied into the project");
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: nch,"));
    studio.click(|label| label == "Edit");
    type_text(&mut studio, ".model nch NMOS (LEVEL=1 VTO=0.55)");
    studio.click(|label| label == "Save");
    assert_eq!(
        said(&studio),
        "Saved nch in the project's copy of alpha.lib. Undo takes the save back."
    );
    let copy = |studio: &ModelsStudio| {
        let copy = studio
            .app
            .state
            .model
            .model_library_manager
            .get_library(&library)
            .expect("the copy is the project's")
            .clone();
        assert!(matches!(
            copy.source_authority,
            ModelSourceAuthority::RetainedImport { .. }
        ));
        copy
    };
    let kept = copy(&studio);
    assert_eq!(
        String::from_utf8_lossy(&kept.source_contents[0].bytes),
        "* alpha process\n.model nch NMOS (LEVEL=1 VTO=0.55)\n.model pch PMOS (LEVEL=1 VTO=-0.7)\n"
    );
    assert_eq!(
        kept.models
            .get("nch")
            .and_then(|card| card.parameters.get("vto")),
        Some(&0.55)
    );
    assert_eq!(
        std::fs::read_to_string(folder.0.join("alpha.lib")).expect("the file reads"),
        file,
        "the file copied from is as it was"
    );

    studio.app.execute_command_key(ids::UNDO);
    assert_eq!(
        copy(&studio)
            .models
            .get("nch")
            .and_then(|card| card.parameters.get("vto")),
        Some(&0.7),
        "Undo takes the save back"
    );
}

/// An edit of a linked file's part a recovered autosave brings back opens
/// where it was, still to be written into the file, and Save writes it.
#[test]
fn a_recovered_edit_of_a_linked_part_is_saved_into_its_file() {
    let folder = Folder::new();
    let (mut app, library) = linked_project(
        &folder.0,
        "alpha.lib",
        b"* alpha process\n.model nch NMOS (LEVEL=1 VTO=0.7)\n",
    );
    let key = app
        .state
        .model
        .parts_index()
        .part_named(&library, "nch")
        .map(|part| part.key.clone())
        .expect("the part is listed");
    app.state.model.recovered_model_edit = Some(UnsavedModelEdit {
        key,
        site: None,
        name: "nch".to_owned(),
        card: "nch".to_owned(),
        bins: Vec::new(),
        bin: 0,
        library: Some(library),
        subcircuit: false,
        new: false,
        text: ".model nch NMOS (LEVEL=1 VTO=0.6)".to_owned(),
        saved: ".model nch NMOS (LEVEL=1 VTO=0.7)".to_owned(),
        points: Vec::new(),
        saved_points: Vec::new(),
    });
    let mut studio = ModelsStudio::open(app);
    let state = &mut studio.app.state;
    state.models.keep_unsaved_model_edit(&mut state.model);
    studio.pass(Vec::new());
    let edit = studio.app.state.models.workspace.editing.as_ref();
    assert!(
        edit.is_some_and(|edit| edit.unsaved() && !edit.read_only && !edit.new),
        "the edit comes back where it was"
    );
    studio.click(|label| label == "Save");
    assert_eq!(said(&studio), "Saved nch in alpha.lib.");
    assert_eq!(
        std::fs::read_to_string(folder.0.join("alpha.lib")).expect("the file reads"),
        "* alpha process\n.model nch NMOS (LEVEL=1 VTO=0.6)\n"
    );
}

#[test]
fn editing_fast_corner_preserves_typical_in_either_order() {
    use crate::feature_tests::engineer::{Engineer, Scratch};
    let tt = ".lib tt\n.model dx d(is=1e-14)\n.endl tt\n";
    let ff = ".lib ff\n.model dx d(is=1e-12)\n.endl ff\n";
    for source in [
        format!("* corners\n{tt}{ff}"),
        format!("* corners\n{ff}{tt}"),
    ] {
        let file = Scratch::new("diodes.lib", &source);
        let mut e = Engineer::new_project("diodes");
        assert_eq!(e.add_model_file(&file.0), Ok("diodes".to_owned()));
        crate::feature_tests::simulate::model_file::place_test_diode(&mut e);
        e.setup_page("Models");
        e.model_section("tt", "ff");
        let mut studio = ModelsStudio::open(e.replay.app);
        studio.click(|label| label.starts_with("Name: dx,"));
        studio.click(|label| label == "Edit");
        let edit = studio.app.state.models.workspace.editing.as_ref().unwrap();
        assert_eq!(edit.text.to_string(), ".model dx d(is=1e-12)");
        assert_eq!(edit.site.as_ref().unwrap().section.as_deref(), Some("ff"));
        type_text(&mut studio, ".model dx d(is=7e-12)");
        studio.click(|label| label == "Save");
        assert!(saved_cleanly(&studio), "{}", said(&studio));
        let expected = source.replace("1e-12", "7e-12");
        assert_eq!(std::fs::read_to_string(&file.0).unwrap(), expected);
        let library = studio
            .app
            .state
            .model
            .model_library_manager
            .get_library("diodes")
            .unwrap();
        assert_eq!(library.source_contents[0].bytes[..], *expected.as_bytes());
        let catalog = studio.app.state.model.parts_index();
        assert_eq!(
            catalog.part_named("diodes", "dx").unwrap().text.as_deref(),
            Some(".model dx d(is=7e-12)")
        );
        studio
            .app
            .state
            .workbench
            .activate(rspice_app_state::workbench::workspace::Workspace::Models);
        crate::feature_tests::desktop_review::capture(&mut studio.app, "model-editor");
        e.replay.app = studio.app;
        e.top_sheet();
        crate::feature_tests::simulate::model_file::check_saved_diode(&mut e, 7e-12);
    }
}

/// The process file selects a nested vendor member whose corners occur in
/// the opposite order. Recovery must retain the exact selected definition.
#[test]
fn recovered_corner_edit_changes_only_the_selected_nested_vendor_card() {
    use crate::feature_tests::engineer::{Engineer, Scratch};

    let process = "* foundry\n.lib tt\n.lib 'cards/diodes.lib' tt\n.endl tt\n.lib ff\n.lib 'cards/diodes.lib' ff\n.endl ff\n";
    let cards = "* devices\r\n.lib ff\r\n.model dx d(is=1e-12)\r\n.endl ff\r\n.lib tt\r\n.model dx d(is=1e-14)\r\n.endl tt\r\n";
    let root = Scratch::new("process.lib", process);
    let member = root.0.with_file_name("cards").join("diodes.lib");
    std::fs::create_dir(member.parent().unwrap()).unwrap();
    std::fs::write(&member, cards).unwrap();
    let mut engineer = Engineer::new_project("process");
    assert_eq!(engineer.add_model_file(&root.0), Ok("process".into()));
    crate::feature_tests::simulate::model_file::place_test_diode(&mut engineer);
    engineer.setup_page("Models");
    engineer.model_section("tt", "ff");
    let mut studio = ModelsStudio::open(engineer.replay.app);
    studio.click(|label| label.starts_with("Name: dx,"));
    studio.click(|label| label == "Edit");
    type_text(&mut studio, ".model dx d(is=7e-12)");
    let state = &mut studio.app.state;
    state.models.keep_unsaved_model_edit(&mut state.model);
    let recovered = state.model.unsaved_model_edit.take().unwrap();
    let site = recovered.site.as_ref().unwrap();
    assert_eq!(site.section.as_deref(), Some("ff"));
    assert_eq!(
        site.member.path.canonicalize().unwrap(),
        member.canonicalize().unwrap()
    );
    state.models.workspace.editing = None;
    state.model.recovered_model_edit = Some(recovered);
    state.models.keep_unsaved_model_edit(&mut state.model);
    studio.pass(Vec::new());
    assert_eq!(std::fs::read(&member).unwrap(), cards.as_bytes());
    studio.click(|label| label == "Save");
    assert!(saved_cleanly(&studio), "{}", said(&studio));
    assert_eq!(std::fs::read(&root.0).unwrap(), process.as_bytes());
    let expected = cards.replace("1e-12", "7e-12");
    assert_eq!(std::fs::read(&member).unwrap(), expected.as_bytes());
    let held = studio
        .app
        .state
        .model
        .model_library_manager
        .get_library("process")
        .unwrap();
    let copy = held
        .source_contents
        .iter()
        .find(|source| source.path.ends_with("diodes.lib"))
        .unwrap();
    assert_eq!(copy.bytes[..], *expected.as_bytes());
    engineer.replay.app = studio.app;
    engineer.top_sheet();
    crate::feature_tests::simulate::model_file::check_saved_diode(&mut engineer, 7e-12);
}

/// A transistor a foundry wrote as three size bins, and a card after them.
const BINNED: &str = "* bins\n\
                      .model nch.1 NMOS (LEVEL=1 VTO=0.71 LMIN=1u LMAX=2u WMIN=1u WMAX=9u)\n\
                      .model nch.2 NMOS (LEVEL=1 VTO=0.72 LMIN=2u LMAX=3u WMIN=1u WMAX=9u)\n\
                      .model nch.3 NMOS (LEVEL=1 VTO=0.73 LMIN=3u LMAX=4u WMIN=1u WMAX=9u)\n\
                      .model other NMOS (LEVEL=1 VTO=0.5)\n";

/// Open the size bin `bin` of the model being edited, from the list on the
/// editor's bar.
fn open_bin(studio: &mut ModelsStudio, bin: &str) {
    studio.click(|label| label == "Size bin");
    studio.click(|label| label == bin);
}

/// What the project's library `library` holds, card by card in its file's
/// order, with each one's threshold.
fn cards_of(studio: &ModelsStudio, library: &str) -> Vec<(String, f64)> {
    let manager = &studio.app.state.model.model_library_manager;
    let library = manager.get_library(library).expect("the library is held");
    let mut cards = library.models.values().collect::<Vec<_>>();
    cards.sort_by_key(|card| card.source_line);
    let cards = cards.into_iter();
    cards
        .map(|card| (card.name.clone(), card.parameters["vto"]))
        .collect()
}

fn held(cards: &[(&str, f64)]) -> Vec<(String, f64)> {
    let cards = cards.iter();
    cards
        .map(|(name, vto)| ((*name).to_owned(), *vto))
        .collect()
}

/// A copy of a transistor written as size bins holds every bin, so it takes
/// the whole family's place in a run and leaves no size without a bin.
#[test]
fn a_copy_of_a_binned_transistor_keeps_every_size_bin() {
    let folder = Folder::new();
    let (app, _) = linked_project(&folder.0, "bins.lib", BINNED.as_bytes());
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: nch,"));
    studio.click(|label| label == "Edit a copy in this project");
    open_bin(&mut studio, "nch.2");
    type_text(
        &mut studio,
        ".model nch.2 NMOS (LEVEL=1 VTO=0.62 LMIN=2u LMAX=3u WMIN=1u WMAX=9u)",
    );
    studio.click(|label| label == "Save");
    assert_eq!(
        said(&studio),
        "Saved nch with its 3 size bins in the project's own models. Undo takes the save back."
    );
    assert!(saved_cleanly(&studio));
    assert_eq!(
        cards_of(&studio, "nch project"),
        held(&[("nch.1", 0.71), ("nch.2", 0.62), ("nch.3", 0.73)])
    );

    // One bin of the copy saved again, then the transistor given another
    // name by the text of one bin.
    open_bin(&mut studio, "nch.3");
    type_text(&mut studio, ".model nch.3 NMOS (LEVEL=1 VTO=0.63)");
    studio.click(|label| label == "Save");
    assert_eq!(
        said(&studio),
        "Saved nch.3 in the project's own models. Undo takes the save back."
    );
    type_text(&mut studio, ".model slow.3 NMOS (LEVEL=1 VTO=0.63)");
    studio.click(|label| label == "Save");
    assert_eq!(
        said(&studio),
        "Saved slow with its 3 size bins in the project's own models. Undo takes the save back."
    );
    assert_eq!(
        cards_of(&studio, "nch project"),
        held(&[("slow.1", 0.71), ("slow.2", 0.62), ("slow.3", 0.63)])
    );
    assert!(saved_cleanly(&studio));
    assert_eq!(
        std::fs::read_to_string(folder.0.join("bins.lib")).expect("the file reads"),
        BINNED,
        "the file it was copied from is as it was"
    );
}

/// A size bin edited in its file is the one written, by its name, and two
/// changed together are both written, one having grown by a line; Discard
/// takes every bin back at once, and Undo that in one step.
#[test]
fn a_size_bin_is_saved_in_its_file_under_its_own_name() {
    let folder = Folder::new();
    let (app, _) = linked_project(&folder.0, "bins.lib", BINNED.as_bytes());
    let mut studio = ModelsStudio::open(app);
    studio.click(|label| label.starts_with("Name: nch,"));
    studio.click(|label| label == "Edit");
    open_bin(&mut studio, "nch.3");
    type_text(&mut studio, ".model nch.3 NMOS (LEVEL=1 VTO=0.63)");
    studio.click(|label| label == "Save");
    assert_eq!(said(&studio), "Saved nch.3 in bins.lib.");

    open_bin(&mut studio, "nch.1");
    type_text(&mut studio, ".model nch.1 NMOS (LEVEL=1\n+ VTO=0.61)");
    open_bin(&mut studio, "nch.3");
    type_text(&mut studio, ".model nch.3 NMOS (LEVEL=1 VTO=0.64)");
    studio.click(|label| label == "Discard");
    assert!(saved_cleanly(&studio), "Discard takes every bin back");
    studio.click(|label| label == "Undo");
    studio.click(|label| label == "Save");
    assert_eq!(said(&studio), "Saved nch.1 and nch.3 in bins.lib.");
    assert!(saved_cleanly(&studio));

    // The bin below the one that grew is written where it stands now.
    open_bin(&mut studio, "nch.2");
    type_text(&mut studio, ".model nch.2 NMOS (LEVEL=1 VTO=0.62)");
    studio.click(|label| label == "Save");
    assert_eq!(said(&studio), "Saved nch.2 in bins.lib.");
    assert_eq!(
        std::fs::read_to_string(folder.0.join("bins.lib")).expect("the file reads"),
        "* bins\n\
         .model nch.1 NMOS (LEVEL=1\n+ VTO=0.61)\n\
         .model nch.2 NMOS (LEVEL=1 VTO=0.62)\n\
         .model nch.3 NMOS (LEVEL=1 VTO=0.64)\n\
         .model other NMOS (LEVEL=1 VTO=0.5)\n"
    );
}
