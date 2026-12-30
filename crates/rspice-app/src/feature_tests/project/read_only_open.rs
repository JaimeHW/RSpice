//! A project this window cannot or should not write opens read-only, through
//! whole application frames: the notice under the toolbar says why in every
//! workspace, every write is refused with that reason, and its one action
//! changes it.

#![cfg(not(target_arch = "wasm32"))]

use std::io::Write as _;

use crate::workbench::RSpiceApp;
use rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome;
use rspice_app_services::io::durable_file::open_lease::{OpenLeaseHolder, UnwritableFolder};
use rspice_app_services::workbench::lifecycle::project_checkpoint::{
    self, ProjectCheckpointReason,
};
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    ConflictSide, DestinationAuthority, SaveScope, canonical_native_path,
};
use rspice_app_state::state::write_policy::OpenedReadOnly;
use rspice_app_state::workbench::workspace::Workspace;

use super::recovery_frames::{app_frame, click_on, offscreen, painted, saved_project};

const PROJECT: &str = "idle.rspiceproj";

/// A project saved by a window that has since closed, so nothing holds it.
fn closed_project(label: &str) -> std::path::PathBuf {
    let (app, root) = saved_project(label);
    drop(app);
    root
}

/// Why `command` is greyed, failing when it is not.
fn greyed_for(
    app: &RSpiceApp,
    command: rspice_app_project::workbench::project::commands::ProjectCommand,
) -> String {
    use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;
    match app.command_availability(command.key()) {
        CommandAvailability::Disabled(reason) => reason.to_owned(),
        other => panic!("{command:?} is greyed: {other:?}"),
    }
}

/// What two frames of `app` paint: the first lays the notice out.
fn shown(app: &mut RSpiceApp) -> egui::FullOutput {
    let ctx = offscreen();
    app_frame(&ctx, app, Vec::new());
    app_frame(&ctx, app, Vec::new())
}

/// A project a later release saved opens read-only and says so, because a
/// save here would drop what this one does not know; a copy can be saved. One
/// whose own parts this release cannot read is named as such, not as damaged.
#[test]
fn a_project_saved_by_a_newer_release_opens_read_only_and_says_so() {
    let root = closed_project("newer-release");
    let path = root.join(PROJECT);
    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    saved["version"]["minor"] = (rspice_project::ProjectVersion::current().minor + 1).into();
    saved["a_later_setting"] = "kept".into();
    std::fs::write(&path, serde_json::to_vec_pretty(&saved).unwrap()).unwrap();

    let mut app = RSpiceApp::test_instance();
    assert!(app.state.load_project_from_path(&path), "it opens");
    assert_eq!(
        app.state.model.safe_mode.opened_read_only,
        Some(OpenedReadOnly::SavedByNewer)
    );
    let output = shown(&mut app);
    assert!(painted(&output).contains("a newer version of RSpice saved this project"));
    let before = std::fs::read(&path).unwrap();
    assert!(!app.state.save_project_to_path(&path));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let copy = root.join("copy.rsproj");
    assert!(app.state.save_project_to_path(&copy));
    assert_eq!(app.state.model.safe_mode.opened_read_only, None);

    saved["workspace"]["open_views"] = "in another form".into();
    let error = rspice_project::persistence::ProjectRead::read(
        serde_json::to_vec(&saved).unwrap().as_slice(),
        None,
    )
    .unwrap()
    .decode()
    .unwrap_err();
    assert!(matches!(
        error,
        rspice_project::ProjectIoError::ParseError { .. }
    ));
    std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
    let error = rspice_project::persistence::ProjectRead::read(
        std::fs::File::open(&path).unwrap(),
        Some(&path),
    )
    .unwrap()
    .decode()
    .unwrap_err();
    assert!(
        error.to_string().contains("saved by a newer RSpice"),
        "{error}"
    );
    drop(app);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_project_in_a_folder_that_cannot_be_written_opens_read_only_and_says_why() {
    let root = closed_project("read-only-folder");
    let path = root.join(PROJECT);
    let denied = UnwritableFolder::deny_new_files(&root).expect("the folder takes no new file");
    if denied.still_writable() {
        // An account the folder's permissions do not bind, as root.
        let _ = writeln!(
            std::io::stderr(),
            "this account writes the folder despite its permissions; skipping the read-only open"
        );
        return;
    }
    let before = std::fs::read(&path).unwrap();

    let mut app = RSpiceApp::test_instance();
    assert!(
        app.state.load_project_from_path(&path),
        "the project opens: the folder could be read"
    );
    let Some(OpenedReadOnly::FolderNotWritable { folder }) =
        app.state.model.safe_mode.opened_read_only.clone()
    else {
        panic!(
            "the project opened read-only for its folder: {:?}",
            app.state.model.safe_mode.opened_read_only
        );
    };
    assert_eq!(
        std::fs::canonicalize(&folder).unwrap(),
        std::fs::canonicalize(&root).unwrap()
    );
    assert!(app.state.model.safe_mode.project_read_only());
    // Save is greyed naming the folder it cannot write.
    app.state.workbench.activate(Workspace::Design);
    assert_eq!(
        greyed_for(
            &app,
            rspice_app_project::workbench::project::commands::ProjectCommand::Save
        ),
        format!(
            "the project is open read-only because its folder \u{201c}{}\u{201d} cannot be written",
            folder.display()
        )
    );

    for workspace in [Workspace::Project, Workspace::Design, Workspace::Results] {
        app.state.workbench.activate(workspace);
        let text = painted(&shown(&mut app));
        assert!(
            text.contains("Opened read-only: the folder"),
            "{workspace:?} says why the project is read-only:\n{text}"
        );
        assert!(text.contains("Save as\u{2026}"), "{workspace:?}:\n{text}");
    }

    let refused = app.state.save_project_scope(SaveScope::AllDocuments);
    assert!(
        matches!(
            &refused,
            SaveRequestOutcome::Failed(reason)
                if reason.contains("Opened read-only: the folder")
        ),
        "a save to the read-only folder is refused with the reason: {refused:?}"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the file is unchanged"
    );

    // Save as to a folder this window can write keeps the project there, and
    // the project is writable again.
    let writable = rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir(
        "read-only-folder-kept",
    );
    let kept = writable.join(PROJECT);
    assert!(
        app.state.model.schematic_edit_read_only(),
        "the sheet of a read-only project is locked"
    );
    assert!(app.state.save_project_as_to_path(&kept));
    assert_eq!(app.state.model.safe_mode.opened_read_only, None);
    assert!(!app.state.model.safe_mode.project_read_only());
    assert!(
        !app.state.model.schematic_edit_read_only(),
        "the sheet takes a part once it can be saved"
    );
    assert!(!painted(&shown(&mut app)).contains("Opened read-only"));
    drop(denied);
}

#[test]
fn a_project_file_marked_read_only_opens_read_only() {
    let root = closed_project("read-only-file");
    let path = root.join(PROJECT);
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions.clone()).unwrap();

    let mut app = RSpiceApp::test_instance();
    assert!(app.state.load_project_from_path(&path));
    assert_eq!(
        app.state.model.safe_mode.opened_read_only,
        Some(OpenedReadOnly::FileReadOnly)
    );
    let text = painted(&shown(&mut app));
    assert!(
        text.contains("Opened read-only: the project file is marked read-only."),
        "{text}"
    );
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&path, permissions).unwrap();
}

/// The sheet follows the project it belongs to, whichever project was open
/// before it: one that can be written is drawn in, one that cannot is not.
#[test]
fn a_sheet_is_locked_only_in_a_project_open_read_only() {
    let writable = closed_project("sheet-writable").join(PROJECT);
    let locked = closed_project("sheet-locked").join(PROJECT);
    let mut permissions = std::fs::metadata(&locked).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&locked, permissions.clone()).unwrap();

    let mut app = RSpiceApp::test_instance();
    for (path, takes_a_part) in [(&writable, true), (&locked, false), (&writable, true)] {
        assert!(app.state.load_project_from_path(path));
        assert_eq!(
            app.state.model.schematic_edit_read_only(),
            !takes_a_part,
            "{}",
            path.display()
        );
    }
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&locked, permissions).unwrap();
}

/// A project open read-only greys Save, and New deck on the Netlist page,
/// each saying why before it is pressed. Save on the Netlist page stays
/// open, since there it may write a deck file of its own.
#[test]
fn a_project_open_read_only_greys_save_and_new_deck_saying_why() {
    use rspice_app_code::workbench::code::commands::SourceCommand;
    use rspice_app_project::workbench::project::commands::ProjectCommand;
    use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;

    let root = closed_project("read-only-greys");
    let path = root.join(PROJECT);
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions.clone()).unwrap();

    let mut app = RSpiceApp::test_instance();
    assert!(app.state.load_project_from_path(&path));
    let reason = "the project is open read-only because its file is marked read-only";
    app.state.workbench.activate(Workspace::Design);
    assert_eq!(
        app.command_availability(ProjectCommand::Save.key()),
        CommandAvailability::Disabled(reason),
    );
    assert_eq!(
        app.command_availability(ProjectCommand::SaveAs.key()),
        CommandAvailability::Available,
        "Save as keeps the work in another file"
    );

    app.state.workbench.activate(Workspace::Netlist);
    assert_eq!(
        app.command_availability(SourceCommand::NewDeck.key()),
        CommandAvailability::Disabled(reason),
    );
    assert_eq!(
        app.command_availability(ProjectCommand::Save.key()),
        CommandAvailability::Available,
    );

    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&path, permissions).unwrap();
}

/// A project file marked read-only while the project is open is not written
/// over: Save leaves the file as it was and the work unsaved, and says why on
/// the Console. A Save As to another file keeps the work.
#[test]
fn a_project_file_marked_read_only_while_open_is_not_written_over() {
    let (mut app, root) = saved_project("marked-read-only-while-open");
    let path = root.join(PROJECT);
    place_part(&mut app, 1);
    let saved = std::fs::read(&path).unwrap();
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions.clone()).unwrap();

    let refused = app.state.save_project_scope(SaveScope::AllDocuments);
    assert!(
        matches!(refused, SaveRequestOutcome::Failed(_)),
        "{refused:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), saved, "nothing was written");
    assert!(
        !app.state.closing_loses_nothing(),
        "the work is still unsaved"
    );

    let said = app
        .state
        .model
        .log_buffer
        .entries()
        .map(|entry| entry.message.clone())
        .collect::<Vec<_>>();
    assert!(
        said.iter()
            .any(|line| line.contains("is marked read-only. Nothing was saved")),
        "{said:?}"
    );

    let kept = root.join("kept.rspiceproj");
    assert!(app.state.save_project_as_to_path(&kept));
    assert!(app.state.closing_loses_nothing());
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&path, permissions).unwrap();
}

#[test]
fn a_second_window_is_told_who_has_the_project_and_opens_it_read_only() {
    let (mut first, root) = saved_project("second-window");
    let path = root.join(PROJECT);
    assert_eq!(first.state.model.safe_mode.opened_read_only, None);

    let mut second = RSpiceApp::test_instance();
    assert!(second.state.load_project_from_path(&path));
    let me = OpenLeaseHolder::this_process(0);
    let Some(OpenedReadOnly::OpenElsewhere {
        holder: Some(holder),
    }) = second.state.model.safe_mode.opened_read_only.clone()
    else {
        panic!(
            "the second window is told the project is open: {:?}",
            second.state.model.safe_mode.opened_read_only
        );
    };
    assert_eq!(
        (holder.user.as_str(), holder.machine.as_str()),
        (me.user.as_str(), me.machine.as_str())
    );
    assert!(holder.since_unix_ms > 0, "the holder says since when");
    // Save is greyed naming who has the project open.
    second.state.workbench.activate(Workspace::Design);
    let greyed = greyed_for(
        &second,
        rspice_app_project::workbench::project::commands::ProjectCommand::Save,
    );
    assert!(
        greyed.starts_with(&format!(
            "the project is open read-only because {} has had it open since ",
            holder.display_name()
        )),
        "{greyed}"
    );

    let output = shown(&mut second);
    let text = painted(&output);
    assert!(
        text.contains("has had this project open since"),
        "the notice names who holds it and since when:\n{text}"
    );

    // "Open anyway" is one click, and the project is writable at once.
    let ctx = offscreen();
    app_frame(&ctx, &mut second, Vec::new());
    let output = app_frame(&ctx, &mut second, Vec::new());
    app_frame(&ctx, &mut second, click_on(&output, "Open anyway"));
    assert_eq!(second.state.model.safe_mode.opened_read_only, None);
    assert!(!second.state.model.safe_mode.project_read_only());
    assert!(
        !second.state.model.schematic_edit_read_only(),
        "the sheet is unlocked with the project"
    );
    assert!(!painted(&app_frame(&ctx, &mut second, Vec::new())).contains("Opened read-only"));

    // Once the first window lets the project go, a window that opens it
    // holds it.
    first.state.close_project_discard(
        rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectCloseDestination::EmptyWorkbench,
    );
    drop(second);
    let mut third = RSpiceApp::test_instance();
    assert!(third.state.load_project_from_path(&path));
    assert_eq!(third.state.model.safe_mode.opened_read_only, None);
    assert!(canonical_native_path(&third.state.platform).is_some());
    drop(first);
}

fn place_part(app: &mut RSpiceApp, index: i32) {
    app.state.model.schematic.with_undo("Place", |schematic| {
        schematic.add_component(
            rspice_app_state::state::ComponentType::Capacitor,
            rspice_app_state::state::Point::new(40 * index, 0),
        );
    });
    app.state.sync_active_schematic_to_workspace();
}

fn parts(app: &RSpiceApp) -> usize {
    app.state
        .model
        .schematic
        .editor_ref()
        .design
        .document()
        .components
        .len()
}

/// Two windows with one project open to write: the first placed a part and
/// saved, the second placed two and met that save with its own.
struct MetSave {
    first: RSpiceApp,
    second: RSpiceApp,
    root: std::path::PathBuf,
    /// The parts the project held before either window placed one.
    before: usize,
    /// The project file as the first window saved it.
    first_saved: Vec<u8>,
}

impl MetSave {
    fn new(label: &str) -> Self {
        let (mut first, root) = saved_project(label);
        let path = root.join(PROJECT);
        let mut second = RSpiceApp::test_instance();
        assert!(second.state.load_project_from_path(&path));
        assert!(crate::workbench::app_state::services_access::open_anyway(
            &mut second.state
        ));
        let before = parts(&second);

        place_part(&mut first, 1);
        assert!(matches!(
            first.state.save_project_scope(SaveScope::AllDocuments),
            SaveRequestOutcome::CanonicalComplete
        ));
        let first_saved = std::fs::read(&path).unwrap();

        place_part(&mut second, 2);
        place_part(&mut second, 3);
        let met = second.state.save_project_scope(SaveScope::AllDocuments);
        assert!(matches!(met, SaveRequestOutcome::Failed(_)), "{met:?}");
        let met = Self {
            first,
            second,
            root,
            before,
            first_saved,
        };
        assert_eq!(met.on_disk(), met.first_saved, "nothing was written");
        met
    }

    fn on_disk(&self) -> Vec<u8> {
        std::fs::read(self.root.join(PROJECT)).unwrap()
    }

    /// Answer the second window's question.
    fn answer(&mut self, button: &str) {
        let ctx = offscreen();
        app_frame(&ctx, &mut self.second, Vec::new());
        let asked = app_frame(&ctx, &mut self.second, Vec::new());
        app_frame(&ctx, &mut self.second, click_on(&asked, button));
    }

    /// The project as the second window's checkpoint made for `reason`
    /// holds it.
    fn kept_for(
        &self,
        reason: ProjectCheckpointReason,
    ) -> rspice_app_services::io::ProjectSnapshot {
        let listed = project_checkpoint::list(&self.second.state.model).unwrap();
        let kept = listed
            .checkpoints
            .iter()
            .find(|checkpoint| checkpoint.reason() == reason)
            .unwrap_or_else(|| panic!("no checkpoint is kept for {reason:?}"));
        project_checkpoint::load(kept).unwrap()
    }
}

/// The version "Save over it" replaces is another person's, so the
/// checkpoint kept is of that version and not of the older one this window
/// had opened.
#[test]
fn saving_over_another_version_keeps_that_version_as_a_checkpoint() {
    let mut met = MetSave::new("save-over-checkpoint");
    let theirs = met
        .first
        .state
        .platform
        .project_lifecycle
        .accepted_snapshot()
        .unwrap();
    met.answer("Save over it");
    assert_ne!(met.on_disk(), met.first_saved, "the project was written");
    let kept = met.kept_for(ProjectCheckpointReason::Save);
    assert_eq!(
        project_checkpoint::differences_between(&kept, &theirs).unwrap(),
        [],
        "the checkpoint holds what the first window saved"
    );
    let _ = std::fs::remove_dir_all(&met.root);
}

/// The work "Open the saved project" drops is kept as a checkpoint first.
#[test]
fn opening_the_saved_version_keeps_the_work_it_replaces_as_a_checkpoint() {
    let mut met = MetSave::new("open-saved-checkpoint");
    let mine =
        rspice_app_services::workbench::lifecycle::project_lifecycle::snapshot(&met.second.state)
            .unwrap();
    met.answer("Open the saved project");
    assert_eq!(
        parts(&met.second),
        met.before + 1,
        "the saved project opens"
    );
    assert_eq!(met.on_disk(), met.first_saved);
    let kept = met.kept_for(ProjectCheckpointReason::OpeningSaved);
    assert_eq!(
        project_checkpoint::differences_between(&kept, &mine).unwrap(),
        [],
        "the checkpoint holds the work this window had"
    );
    let _ = std::fs::remove_dir_all(&met.root);
}

/// "Save over it" is an answer for one save. When that save fails, the
/// file is still another person's: the results' own write leaves it alone,
/// and the next save asks again.
#[test]
fn a_failed_save_over_another_version_leaves_the_question_for_the_next_save() {
    let mut met = MetSave::new("save-over-fails");
    let path = canonical_native_path(&met.second.state.platform).unwrap();
    let held = rspice_app_services::io::durable_file::hold_lease(&path).unwrap();
    met.answer("Save over it");
    drop(held);
    assert_eq!(met.on_disk(), met.first_saved, "the save failed");

    rspice_app_services::workbench::lifecycle::project_lifecycle::write_results(
        &mut met.second.state,
        &path,
        DestinationAuthority::Canonical,
    )
    .expect_err("the file holds another version");
    assert_eq!(met.on_disk(), met.first_saved);

    let again = met.second.state.save_project_scope(SaveScope::AllDocuments);
    assert!(matches!(again, SaveRequestOutcome::Failed(_)), "{again:?}");
    assert!(
        met.second
            .state
            .platform
            .project_lifecycle
            .save_conflict
            .is_some(),
        "the next save asks again"
    );
    let _ = std::fs::remove_dir_all(&met.root);
}

/// A file another program wrote with every document as this window opened
/// it holds nobody else's work: the save goes ahead. Written by a later
/// RSpice, it may hold settings this one does not read, and the save asks.
#[test]
fn a_file_rewritten_with_the_same_documents_is_saved_without_a_question() {
    let (mut app, root) = saved_project("save-same-documents");
    let path = root.join(PROJECT);
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push('\n');
    std::fs::write(&path, &text).unwrap();
    place_part(&mut app, 1);
    let saved = app.state.save_project_scope(SaveScope::AllDocuments);
    assert!(
        matches!(saved, SaveRequestOutcome::CanonicalComplete),
        "{saved:?}"
    );
    assert!(
        !rspice_app_services::workbench::lifecycle::project_lifecycle::has_unsaved_changes(
            &app.state
        )
    );

    let mut newer: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    newer["version"]["minor"] = (rspice_project::ProjectVersion::current().minor + 1).into();
    newer["a_later_setting"] = "kept".into();
    let newer = serde_json::to_vec_pretty(&newer).unwrap();
    std::fs::write(&path, &newer).unwrap();
    place_part(&mut app, 2);
    let met = app.state.save_project_scope(SaveScope::AllDocuments);
    assert!(matches!(met, SaveRequestOutcome::Failed(_)), "{met:?}");
    let conflict = app.state.platform.project_lifecycle.save_conflict.as_ref();
    let asked = conflict.expect("the save asks").sentence();
    assert!(
        asked.contains("A newer version of RSpice wrote it"),
        "{asked}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), newer, "nothing was written");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_save_that_meets_the_file_saved_elsewhere_shows_what_differs_and_saves_over_it_on_request() {
    let MetSave {
        first,
        mut second,
        root,
        before,
        first_saved,
    } = MetSave::new("save-conflict");
    let path = root.join(PROJECT);
    let conflict = second
        .state
        .platform
        .project_lifecycle
        .save_conflict
        .clone()
        .expect("the save asks what to do");
    assert!(
        conflict
            .differences
            .iter()
            .any(|difference| difference.side == ConflictSide::Both),
        "the drawing both windows changed is named: {:?}",
        conflict.differences
    );

    let ctx = offscreen();
    app_frame(&ctx, &mut second, Vec::new());
    let asked = app_frame(&ctx, &mut second, Vec::new());
    let text = painted(&asked);
    assert!(text.contains("The saved project changed"), "{text}");
    assert!(
        text.contains("changed on disk after this window opened it"),
        "{text}"
    );
    assert!(text.contains("Changed in"), "{text}");

    app_frame(&ctx, &mut second, click_on(&asked, "Save over it"));
    assert!(
        second
            .state
            .platform
            .project_lifecycle
            .save_conflict
            .is_none()
    );
    assert_ne!(
        std::fs::read(&path).unwrap(),
        first_saved,
        "this window's project was written"
    );
    assert!(
        !rspice_app_services::workbench::lifecycle::project_lifecycle::has_unsaved_changes(
            &second.state
        ),
        "the save over it leaves nothing unsaved"
    );
    let mut third = RSpiceApp::test_instance();
    assert!(third.state.load_project_from_path(&path));
    assert_eq!(
        parts(&third),
        before + 2,
        "the file holds this window's two parts"
    );
    drop(first);
}
