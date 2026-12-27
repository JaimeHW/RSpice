//! A project's checkpoints through whole saves: where they are kept before
//! and after the project has a file, and what a save adds and removes.

#![cfg(not(target_arch = "wasm32"))]

use super::recovery_frames::saved_project;
use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use rspice_app_services::workbench::lifecycle::durable_records::{MemoryOrigin, block_on};
use rspice_app_services::workbench::lifecycle::project_checkpoint::{
    ProjectCheckpointReason, ProjectCheckpointSummary, capture_for_records, create, delete,
    keep_unsaved_checkpoints_in, list, segments_checkpoints_read,
};
use rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectCloseDestination;
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_state::state::{ComponentType, Point};
use rspice_results::store_reader::kept_segment_name;

/// One more part on the open schematic: a change a save writes.
fn edit(app: &mut RSpiceApp, index: i32) {
    app.state.model.schematic.with_undo("Place", |schematic| {
        schematic.add_component(ComponentType::Capacitor, Point::new(40 * index, 0));
    });
}

/// The open project's checkpoints, newest first, where it keeps them now.
fn listed(app: &RSpiceApp) -> Vec<ProjectCheckpointSummary> {
    list(&app.state.model)
        .expect("the checkpoints are listed")
        .checkpoints
}

/// A save that changes nothing keeps nothing; one that changes the project
/// keeps the version it replaced, at that version's revision.
#[test]
fn only_a_save_that_changes_the_project_keeps_the_version_it_replaced() {
    let (mut app, root) = saved_project("checkpoint-store-before-save");
    let file = root.join("idle.rspiceproj");
    let saved_revision = app.state.model.workspace.content.project.revision().get();
    assert!(app.state.save_project_to_path(&file), "an unchanged save");
    assert!(listed(&app).is_empty(), "an unchanged save keeps nothing");

    edit(&mut app, 0);
    assert!(app.state.save_project_to_path(&file), "a changed save");
    let kept = listed(&app);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].reason(), ProjectCheckpointReason::Save);
    assert_eq!(kept[0].project_revision(), saved_revision);
    let _ = std::fs::remove_dir_all(root);
}

/// The versions two saves replaced are kept with the results they read: the
/// run both hold has one file in their folder, which stays while either
/// checkpoint does and goes with the last. A save that drops the run leaves it
/// there, so restoring a checkpoint brings the run back with its samples.
#[test]
fn the_versions_saves_replaced_share_the_results_they_read() {
    let root = unique_temp_dir("checkpoint-store-results");
    let _unsaved = keep_unsaved_checkpoints_in(root.join("unsaved"));
    let mut state: AppState =
        rspice_app_runs::simulation::controller::test_execution::run_manual_batch_session(
            "a run kept with the version it belongs to
V1 in 0 PULSE(0 1 0 1u 1u 50u 100u)
R1 in out 1k
C1 out 0 10n
.tran 0.1u 300u
.end
",
        );
    state.open_project_session();
    let file = root.join("kept.rspiceproj");
    assert!(state.save_project_to_path(&file), "saved with its run");
    let segment = state
        .platform
        .project_lifecycle
        .result_cache
        .capture(&state.model.simulation)
        .stored_segments()[0]
        .digest;

    state.model.schematic.with_undo("Place", |schematic| {
        schematic.add_component(ComponentType::Capacitor, Point::new(400, 0));
    });
    assert!(state.save_project_to_path(&file), "saved with a part more");
    assert_eq!(state.model.simulation.delete_runs(|_| false), 1);
    assert!(state.save_project_to_path(&file), "saved without the run");

    let kept = list(&state.model).expect("listed").checkpoints;
    assert_eq!(kept.len(), 2);
    let results = root.join("kept.rspice-recovery").join("results");
    let files = || {
        std::fs::read_dir(&results)
            .into_iter()
            .flatten()
            .flatten()
            .map(|file| file.file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(files(), [kept_segment_name(&segment)]);
    let length = std::fs::metadata(results.join(kept_segment_name(&segment)))
        .expect("the run's file")
        .len();
    for checkpoint in &kept {
        assert_eq!(checkpoint.reason(), ProjectCheckpointReason::Save);
        assert_eq!(checkpoint.results_bytes(), length);
    }
    delete(&kept[1]).expect("deleted");
    assert_eq!(files(), [kept_segment_name(&segment)]);
    delete(&kept[0]).expect("deleted");
    assert!(files().is_empty(), "no checkpoint reads it any more");
    drop(state);
    let _ = std::fs::remove_dir_all(root);
}

/// A save in the browser keeps, in the project's results store, every segment a checkpoint of
/// the project reads: a checkpoint that holds a run names its segment after the run has left
/// the project, and a checkpoint of another project names none.
#[test]
fn a_browser_checkpoint_names_the_segment_of_the_run_it_holds_for_the_save_to_keep() {
    let mut state: AppState =
        rspice_app_runs::simulation::controller::test_execution::run_manual_batch_session(
            "a run a browser checkpoint holds
V1 in 0 PULSE(0 1 0 1u 1u 50u 100u)
R1 in out 1k
C1 out 0 10n
.tran 0.1u 300u
.end
",
        );
    state.open_project_session();
    let segment = state
        .platform
        .project_lifecycle
        .result_cache
        .capture(&state.model.simulation)
        .stored_segments()[0]
        .digest;
    let records = MemoryOrigin::new(None).store();
    let capture = capture_for_records(&state, ProjectCheckpointReason::LibraryDeletion, None)
        .expect("the project is read for its checkpoint");
    block_on(capture.publish(&*records, None)).expect("the checkpoint is kept");
    drop(std::mem::take(&mut state.model.simulation));

    let project = state.model.workspace.content.project.id().to_string();
    let named =
        block_on(segments_checkpoints_read(&*records, &project)).expect("the checkpoints read");
    assert!(
        named.contains(&segment.0),
        "the checkpoint's run segment {segment} is not kept: {named:?}"
    );
    let other = block_on(segments_checkpoints_read(
        &*records,
        &uuid::Uuid::new_v4().to_string(),
    ))
    .expect("the checkpoints read");
    assert!(other.is_empty(), "another project's save keeps {other:?}");
}

/// The autosave holds unsaved work; a save of every document leaves none, so
/// it goes.
#[test]
fn a_save_of_every_document_removes_the_autosave() {
    let (mut app, root) = saved_project("checkpoint-store-autosave");
    edit(&mut app, 0);
    create(&mut app.state, ProjectCheckpointReason::Autosave).expect("the autosave is written");
    create(&mut app.state, ProjectCheckpointReason::LibraryDeletion)
        .expect("another one is written");
    assert!(
        app.state
            .save_project_to_path(&root.join("idle.rspiceproj"))
    );
    let reasons = listed(&app)
        .iter()
        .map(ProjectCheckpointSummary::reason)
        .collect::<Vec<_>>();
    assert!(
        !reasons.contains(&ProjectCheckpointReason::Autosave),
        "{reasons:?}"
    );
    assert!(
        reasons.contains(&ProjectCheckpointReason::LibraryDeletion),
        "{reasons:?}"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// A save leaves nothing beside the project but its file and its checkpoints
/// folder: the write's lock file goes with the write. While the project is
/// open, a hidden marker beside it says who has it open; closing the project
/// takes that away too.
#[test]
fn a_save_leaves_only_the_project_and_its_checkpoints_beside_it() {
    let (mut app, root) = saved_project("checkpoint-store-beside");
    edit(&mut app, 0);
    assert!(
        app.state
            .save_project_to_path(&root.join("idle.rspiceproj"))
    );
    let checkpoints = root.join("idle.rspice-recovery");
    let beside = || {
        let mut names = std::fs::read_dir(&root)
            .expect("the folder is read")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    let mut expected = vec![
        "idle.rspiceproj".to_owned(),
        checkpoints
            .file_name()
            .expect("the folder has a name")
            .to_string_lossy()
            .into_owned(),
    ];
    expected.sort();

    let open = beside();
    let markers = open
        .iter()
        .filter(|name| !expected.contains(name))
        .collect::<Vec<_>>();
    assert_eq!(markers.len(), 1, "only the open marker besides: {open:?}");
    assert!(markers[0].starts_with(".rspice-open-"), "{open:?}");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        let attributes = std::fs::metadata(root.join(markers[0]))
            .expect("the marker is there")
            .file_attributes();
        assert_ne!(
            attributes & FILE_ATTRIBUTE_HIDDEN,
            0,
            "the open marker is hidden"
        );
    }

    assert!(
        app.state
            .close_project_discard(ProjectCloseDestination::EmptyWorkbench)
    );
    assert_eq!(
        beside(),
        expected,
        "a closed project leaves its file and checkpoints"
    );
    let _ = std::fs::remove_dir_all(root);
}
