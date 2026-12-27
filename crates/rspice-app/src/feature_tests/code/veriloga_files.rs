//! A Verilog-A source kept in a file of its own, through the ways a session
//! ends and another begins: what the reader typed and had not saved is never
//! replaced by the file, nor the file by what the reader has not seen.

use std::path::{Path, PathBuf};

use crate::workbench::RSpiceApp;
use crate::workbench::app_state::services_access::{restore_checkpoint_in_place, revert_document};
use crate::workbench::session::project_transactions::ChangedSourceAnswer;
use rspice_app_code::workbench::documents::source_editing::read_veriloga_files;
use rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome;
use rspice_app_services::workbench::lifecycle::project_checkpoint::{
    ProjectCheckpointReason, create, load, publish_recovery_copy,
};
use rspice_app_services::workbench::lifecycle::project_lifecycle::{ProjectDocumentId, SaveScope};
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_state::state::{
    Cell, CellViewRef, ProjectSourceBundle, ProjectSourceOwner, View, ViewType,
};
use rspice_project::lifecycle::SaveContinuationEvent;

const RESISTOR: &str = "`include \"disciplines.vams\"\nmodule vres(p, n);\n  inout p, n;\n  electrical p, n;\n  analog I(p, n) <+ V(p, n) / 1k;\nendmodule\n";

/// A saved project with one Verilog-A cell kept in `vres.va` beside it.
struct Kept {
    app: RSpiceApp,
    folder: PathBuf,
    view: CellViewRef,
}

impl Kept {
    fn new(label: &str) -> Self {
        let folder = unique_temp_dir(label);
        let mut app = RSpiceApp::test_instance();
        let library = app
            .state
            .model
            .workspace
            .content
            .project
            .root_library
            .clone();
        let view = CellViewRef::new(&library, "vres", "veriloga");
        let mut cell = Cell::new("vres");
        cell.add_view(View::new("veriloga", ViewType::VerilogA));
        app.state
            .model
            .library_manager
            .edit_library(&library)
            .expect("the project's library")
            .add_cell(cell);
        let mut bundle = ProjectSourceBundle::try_new(
            ProjectSourceOwner::cell_view(view.clone()),
            "vres.va",
            RESISTOR,
            [],
            [],
        )
        .expect("the source is made");
        rspice_app_state::state::workspace::keep_bundle_in_file(&mut bundle, None, Some(&folder))
            .expect("the source is kept in a file");
        app.state
            .model
            .workspace
            .content
            .insert_project_source_bundle(bundle)
            .expect("the source is held");
        let mut kept = Self { app, folder, view };
        kept.save();
        kept
    }

    fn project(&self) -> PathBuf {
        self.folder.join("vres.rspiceproj")
    }

    fn file(&self) -> PathBuf {
        self.folder.join("vres.va")
    }

    fn on_disk(&self) -> String {
        std::fs::read_to_string(self.file()).expect("the source's file")
    }

    fn save(&mut self) {
        let project = self.project();
        assert!(
            self.app.state.save_project_to_path(&project),
            "the project saves"
        );
    }

    /// The program ends and starts again, and opens `project`.
    fn restart_with(&mut self, project: &Path) {
        self.app = RSpiceApp::test_instance();
        assert!(
            self.app.state.load_project_from_path(project),
            "the project opens"
        );
    }

    fn bundle(&self) -> &ProjectSourceBundle {
        self.app
            .state
            .model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(self.view.clone()))
            .expect("the cell's source")
    }

    fn text(&self) -> &str {
        self.bundle().root().content()
    }

    fn type_text(&mut self, text: &str) {
        let (id, path) = {
            let bundle = self.bundle();
            (bundle.id(), bundle.root().logical_path().to_owned())
        };
        assert!(
            self.app
                .state
                .model
                .workspace
                .content
                .replace_project_source_bundle_file(id, &path, text.to_owned())
                .expect("the text is typed")
        );
    }

    /// What Compile, Run and a return to the window do.
    fn read_files(&mut self) {
        read_veriloga_files(
            &mut self.app.state.model,
            &mut self.app.state.code.source_editing,
        );
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn with_line(line: &str) -> String {
    format!("{RESISTOR}{line}\n")
}

/// The text a crash left unsaved is what the editor, a compile and Save use
/// once the reader keeps the recovered changes.
#[test]
fn recovered_veriloga_text_is_kept_until_it_is_saved() {
    let mut kept = Kept::new("veriloga-recovered");
    let typed = with_line("// typed before the crash");
    kept.type_text(&typed);
    let autosave = create(
        &mut kept.app.state,
        ProjectCheckpointReason::LibraryDeletion,
    )
    .expect("the work is kept");
    let project = kept.project();
    kept.restart_with(&project);
    assert_eq!(kept.text(), RESISTOR, "the saved project holds the file");

    restore_checkpoint_in_place(&mut kept.app.state, load(&autosave).expect("read back"))
        .expect("the changes are kept");
    kept.read_files();
    assert_eq!(kept.text(), typed);
    assert_eq!(kept.on_disk(), RESISTOR, "nothing is saved yet");
    kept.save();
    assert_eq!(kept.on_disk(), typed);
}

/// An older version of a project, saved as one of its own beside it, holds
/// its own text, and does not write it over the newer file unasked.
#[test]
fn an_older_version_opened_beside_its_project_holds_its_own_veriloga_text() {
    let mut kept = Kept::new("veriloga-older");
    let older = create(
        &mut kept.app.state,
        ProjectCheckpointReason::LibraryDeletion,
    )
    .expect("the older version is kept");
    let newer = with_line("// newer");
    kept.type_text(&newer);
    kept.save();
    assert_eq!(kept.on_disk(), newer);

    let copy = kept.folder.join("older.rspiceproj");
    publish_recovery_copy(&older, &copy).expect("the older version is saved");
    kept.restart_with(&copy);
    assert_eq!(kept.text(), RESISTOR);
    kept.read_files();
    assert_eq!(kept.text(), RESISTOR);
    assert!(
        !kept.app.state.save_project_to_path(&copy),
        "the save asks before it writes over the newer text"
    );
    assert_eq!(kept.on_disk(), newer);
}

/// Save all asks whose text to keep of a source changed on disk under an
/// unsaved edit, writes nothing while it asks or when the reader cancels, and
/// goes on once it is answered.
#[test]
fn a_save_asks_whose_text_to_keep_of_a_source_changed_on_disk() {
    let mut kept = Kept::new("veriloga-asked");
    let (mine, outside) = (with_line("// mine"), with_line("// outside"));
    kept.type_text(&mine);
    std::fs::write(kept.file(), &outside).expect("the file changes outside");

    for (answer, saved) in [
        (ChangedSourceAnswer::Cancel, None),
        (ChangedSourceAnswer::KeepMine, Some(&mine)),
    ] {
        let outcome = kept.app.state.save_project_scope(SaveScope::AllDocuments);
        let SaveRequestOutcome::CanonicalPending(held) = outcome else {
            panic!("the save waits for the answer: {outcome:?}");
        };
        assert_eq!(
            kept.app
                .state
                .changed_source_asked()
                .and_then(|file| file.path.file_name()),
            kept.file().file_name()
        );
        assert!(kept.app.state.poll_external_save().is_none());
        assert_eq!(kept.on_disk(), outside);
        kept.app.state.answer_changed_source(answer);
        let ended = kept.app.state.poll_external_save();
        match saved {
            None => {
                assert!(
                    matches!(ended, Some(SaveContinuationEvent::Cancelled(id)) if id == held),
                    "{ended:?}"
                );
                assert_eq!(kept.on_disk(), outside);
                assert_eq!(kept.text(), mine);
            }
            Some(text) => {
                assert!(
                    matches!(ended, Some(SaveContinuationEvent::Saved(id)) if id == held),
                    "{ended:?}"
                );
                assert_eq!(kept.on_disk(), *text);
            }
        }
    }
}

/// Revert gives a source kept in a file what the file holds, and an edit
/// made after it is saved like any other.
#[test]
fn an_edit_after_a_revert_is_saved_to_its_file() {
    let mut kept = Kept::new("veriloga-reverted");
    let project = kept.project();
    kept.restart_with(&project);
    kept.type_text(&with_line("// given up"));
    let outside = with_line("// changed in another program");
    std::fs::write(kept.file(), &outside).expect("the file changes outside");
    revert_document(
        &mut kept.app.state,
        ProjectDocumentId::CellView(kept.view.clone()),
    )
    .expect("the view is reverted");
    assert_eq!(kept.text(), outside);

    let typed = format!("{outside}// typed after\n");
    kept.type_text(&typed);
    kept.read_files();
    assert_eq!(kept.text(), typed);
    kept.save();
    assert_eq!(kept.on_disk(), typed);
}
