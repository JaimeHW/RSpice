//! Regression cases for the file integrity audit, using real command routing.
#![cfg(not(target_arch = "wasm32"))]

use super::netlist_workflow::{Folder, app_with_deck, dispatched};
use crate::feature_tests::desktop_review::capture;
use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
use crate::workbench::commands::vocabulary::ShellCommand;
use rspice_app_code::workbench::documents::{
    deck_files::{self, save_as::Links},
    netlist_document::edit_deck_file,
};
use rspice_app_project::workbench::project::commands::ProjectCommand;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::app::dialogs::{
    confirmation::ConfirmationHost, confirmation_state::ConfirmationResponse,
};
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_ui_kit::raster::HeadlessContext as _;
use std::fs;

const SOURCE: &str = "* divider\nV1 out 0 1\nR1 out 0 1k\n.op\n.end\n";
const EDIT: &str = "* divider\nV1 out 0 1\nR1 out 0 2k\n.op\n.end\n";
const LIB: &str = "* include\n.include models.inc\nV1 in 0 1\nR1 in a 1k\nD1 a 0 dmod\n.op\n.end\n";
const MODEL: &str = ".model dmod d is=1e-14\n";
const CHANGED: &str = ".model dmod d is=3e-14\n";
const OTHER: &str = ".model dmod d is=5e-14\n";

fn setup(source: &str) -> (RSpiceApp, Folder) {
    let folder = Folder::new();
    let path = folder.write("A/main.cir", source);
    folder.write("A/models.inc", MODEL);
    folder.write("B/models.inc", OTHER);
    let mut app = app_with_deck(&path);
    assert!(
        app.state
            .save_project_to_path(&folder.0.join("review.rspiceproj"))
    );
    app.state.workbench.activate(Workspace::Netlist);
    assert!(app.state.closing_loses_nothing());
    (app, folder)
}

fn edit(app: &mut RSpiceApp, text: &str) {
    assert!(edit_deck_file(
        &mut app.state.model,
        &mut app.state.code.netlist,
        text.to_owned()
    ));
}

fn include(app: &mut RSpiceApp, folder: &Folder, path: &str, text: &str) {
    let state = &mut app.state;
    let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        deck_id,
        &folder.0.join(path),
        state.workbench.messages(),
    )
    .unwrap();
    edit(app, text);
}

fn root(app: &RSpiceApp) -> &deck_files::OpenFile {
    &app.state.code.netlist.decks.first().unwrap().root
}

#[test]
fn bad_and_empty_checks_preserve_the_disk_baseline_and_save_refuses_even_equal_length_edits() {
    for text in ["", "* broken\nV1 out 0 1\nQ1 out out 0 qn2\n.op\n.end\n"] {
        let (mut app, folder) = setup(SOURCE);
        let path = folder.0.join("A/main.cir");
        let stamp = root(&app).disk.clone().unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        edit(&mut app, text);
        app.execute_command_key(ids::CHECK_AND_NETLIST);
        assert_eq!(fs::read_to_string(&path).unwrap(), SOURCE);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        assert_eq!(root(&app).disk.as_ref(), Some(&stamp));
        assert_eq!(root(&app).pending_save, None);
        assert!(root(&app).dirty);
        let external = SOURCE.replace("1k", "9k");
        fs::write(&path, &external).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        edit(&mut app, EDIT);
        app.execute_command_key(ProjectCommand::Save.key());
        assert_eq!(fs::read_to_string(&path).unwrap(), external);
        assert!(root(&app).dirty && root(&app).disk_change.is_some());
        deck_files::keep_mine(&mut app.state.code.netlist, None);
        app.execute_command_key(ProjectCommand::Save.key());
        assert_eq!(fs::read_to_string(&path).unwrap(), EDIT);
    }
}

#[test]
fn check_reads_the_nested_editor_and_leaves_every_file_untouched() {
    let (mut app, folder) = setup(LIB);
    folder.write("A/models.inc", ".include sub/models.inc\n");
    let nested = folder.write("A/sub/models.inc", ".model wrong d is=7e-14\n");
    let before = fs::metadata(&nested).unwrap().modified().unwrap();
    include(&mut app, &folder, "A/sub/models.inc", CHANGED);
    app.execute_command_key(ids::CHECK_AND_NETLIST);
    assert!(
        app.state
            .prompt_text()
            .unwrap_or_default()
            .contains("checked"),
        "{:?}",
        app.state.prompt_text()
    );
    assert_eq!(
        fs::read_to_string(&nested).unwrap(),
        ".model wrong d is=7e-14\n"
    );
    assert_eq!(fs::metadata(nested).unwrap().modified().unwrap(), before);
    let file = &app
        .state
        .code
        .netlist
        .decks
        .first_snapshot()
        .unwrap()
        .includes[0];
    assert!(file.dirty && file.pending_save.is_none() && file.disk.is_some());
}

#[test]
fn save_all_includes_disk_only_edits_and_close_waits_for_the_write() {
    let (mut app, folder) = setup(SOURCE);
    edit(&mut app, EDIT);
    assert!(!app.state.closing_loses_nothing());
    assert!(app.command_key_enabled(ProjectCommand::Save.key()));
    app.execute_command_key(ProjectCommand::CloseProject.key());
    assert!(app.state.workbench.confirmation_dialog.visible);
    app.answer_confirmation(ConfirmationResponse::Cancel);
    assert_eq!(root(&app).text, EDIT);
    app.execute_command_key(ProjectCommand::Save.key());
    assert_eq!(
        fs::read_to_string(folder.0.join("A/main.cir")).unwrap(),
        EDIT
    );
    assert!(!root(&app).dirty);
    app.execute_command_key(ProjectCommand::CloseProject.key());
    assert!(!app.state.platform.project_lifecycle.is_open());
}

/// A file deleted on disk holds the only copy of its text, so closing asks
/// about it and Save All writes it again, though nothing was typed into it.
#[test]
fn save_all_writes_again_an_include_deleted_on_disk() {
    let (mut app, folder) = setup(LIB);
    let state = &mut app.state;
    let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        deck_id,
        &folder.0.join("A/models.inc"),
        state.workbench.messages(),
    )
    .unwrap();
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    fs::remove_file(folder.0.join("A/models.inc")).unwrap();
    app.state.workbench.activate(Workspace::Design);
    frame(&ctx, &mut app, DESKTOP);
    app.state.workbench.activate(Workspace::Netlist);
    frame(&ctx, &mut app, DESKTOP);
    let file = &app
        .state
        .code
        .netlist
        .decks
        .first_snapshot()
        .unwrap()
        .includes[0];
    assert!(file.deleted && !file.dirty);
    assert!(!app.state.closing_loses_nothing());

    app.execute_command_key(ProjectCommand::Save.key());

    assert_eq!(
        fs::read_to_string(folder.0.join("A/models.inc")).unwrap(),
        MODEL
    );
    assert!(
        !app.state
            .code
            .netlist
            .decks
            .first_snapshot()
            .unwrap()
            .includes[0]
            .deleted
    );
    assert!(app.state.closing_loses_nothing());
}

/// Make the file at `path` read-only; its permissions before.
fn read_only(path: &std::path::Path) -> fs::Permissions {
    let before = fs::metadata(path).unwrap().permissions();
    let mut read_only = before.clone();
    read_only.set_readonly(true);
    fs::set_permissions(path, read_only).unwrap();
    before
}

#[test]
fn exit_checks_dirty_includes_and_a_failed_save_stays_open() {
    let (mut app, folder) = setup(LIB);
    include(&mut app, &folder, "A/models.inc", CHANGED);
    app.execute_command_key(ShellCommand::Exit.key());
    assert!(app.state.workbench.confirmation_dialog.visible && !app.state.shell.exit_requested);
    app.answer_confirmation(ConfirmationResponse::Cancel);
    assert!(!app.state.shell.exit_requested);
    let file = folder.0.join("A/models.inc");
    let writable = read_only(&file);
    app.execute_command_key(ShellCommand::Exit.key());
    app.answer_confirmation(ConfirmationResponse::Yes);
    fs::set_permissions(&file, writable).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), MODEL);
    assert!(!app.state.shell.exit_requested && app.state.external_work());
    app.execute_command_key(ShellCommand::Exit.key());
    app.answer_confirmation(ConfirmationResponse::No);
    assert!(app.state.shell.exit_requested);
}

#[test]
fn edited_deck_files_guard_navigation_and_window_close() {
    use rspice_app_state::workbench::examples::EXAMPLES;
    use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationAction;

    let (mut app, folder) = setup(LIB);
    edit(&mut app, &LIB.replace("1k", "2k"));
    include(&mut app, &folder, "A/models.inc", CHANGED);
    assert!(app.state.external_work());
    for (command, action) in [
        (ProjectCommand::NewProject, ConfirmationAction::ProjectNew),
        (ProjectCommand::OpenProject, ConfirmationAction::ProjectOpen),
    ] {
        app.execute_command_key(command.key());
        assert_eq!(
            app.state.workbench.confirmation_dialog.pending_action,
            Some(action)
        );
        app.answer_confirmation(ConfirmationResponse::Cancel);
    }
    crate::workbench::session::project_transactions::request_example(&mut app.state, EXAMPLES[0]);
    assert_eq!(
        app.state
            .workbench
            .confirmation_dialog
            .pending_example
            .as_deref(),
        Some(EXAMPLES[0].name)
    );
    app.answer_confirmation(ConfirmationResponse::Cancel);

    let mut input = egui::RawInput::default();
    input
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    let output = themed_context().run_headless(input, |ui| app.prepare_frame(ui.ctx()));
    assert!(
        output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&egui::ViewportCommand::CancelClose)
    );
    assert_eq!(
        app.state.workbench.confirmation_dialog.pending_action,
        Some(ConfirmationAction::Exit)
    );
    app.answer_confirmation(ConfirmationResponse::Cancel);
    assert!(!app.state.shell.exit_requested);
    assert!(root(&app).dirty && root(&app).text.contains("2k"));
    assert_eq!(
        fs::read_to_string(folder.0.join("A/models.inc")).unwrap(),
        MODEL
    );
    app.execute_command_key(ProjectCommand::Save.key());
    assert_eq!(
        fs::read_to_string(folder.0.join("A/models.inc")).unwrap(),
        CHANGED
    );
    assert!(
        fs::read_to_string(folder.0.join("A/main.cir"))
            .unwrap()
            .contains("2k")
    );
    assert!(!app.state.external_work());
}

#[test]
fn a_partial_save_keeps_unsaved_tabs_open_and_reports_the_completed_write() {
    let (mut app, folder) = setup(LIB);
    let path = folder.0.join("A/main.cir");
    edit(&mut app, &LIB.replace("1k", "2k"));
    include(&mut app, &folder, "A/models.inc", CHANGED);
    let writable = read_only(&path);
    app.execute_command_key(ProjectCommand::CloseProject.key());
    app.answer_confirmation(ConfirmationResponse::Yes);
    fs::set_permissions(&path, writable).unwrap();
    assert!(app.state.platform.project_lifecycle.is_open());
    assert!(root(&app).dirty && root(&app).text.contains("2k"));
    assert_eq!(fs::read_to_string(&path).unwrap(), LIB);
    assert_eq!(
        fs::read_to_string(folder.0.join("A/models.inc")).unwrap(),
        CHANGED
    );
    assert!(
        !app.state
            .code
            .netlist
            .decks
            .first_snapshot()
            .unwrap()
            .includes[0]
            .dirty
    );
    let failure = format!("{:?}", app.state.raised_notices());
    assert!(
        failure.contains("models.inc") && failure.contains("main.cir"),
        "{failure}"
    );
}

#[test]
fn a_queued_run_never_saves_or_executes_a_later_revision() {
    let (mut app, folder) = setup(SOURCE);
    let hold = rspice_app_runs::workbench::waiting::hold_compiling();
    app.execute_command_key(ids::RUN_SIMULATION);
    assert!(!app.state.runs.waiting.is_empty());
    edit(&mut app, EDIT);
    drop(hold);
    frame(&themed_context(), &mut app, DESKTOP);
    assert!(app.state.runs.waiting.is_empty());
    assert!(root(&app).dirty);
    assert_eq!(
        fs::read_to_string(folder.0.join("A/main.cir")).unwrap(),
        SOURCE
    );
    assert!(!app.state.model.simulation.execution.trigger_simulation);
    assert_eq!(
        app.state
            .model
            .simulation
            .retained
            .executed_decks
            .iter()
            .count(),
        0
    );
}

#[test]
fn save_as_requires_a_choice_and_separate_replacement_consent() {
    for choice in [None, Some(Links::Copy), Some(Links::Original)] {
        let (mut app, folder) = setup(LIB);
        include(&mut app, &folder, "A/models.inc", CHANGED);
        let deck_id = app
            .state
            .code
            .netlist
            .decks
            .first()
            .expect("a deck is open")
            .id;
        assert!(deck_files::show_deck(
            &mut app.state.model,
            &mut app.state.code.netlist,
            deck_id
        ));
        let path = folder.0.join("B/main.cir");
        assert!(!app.state.save_deck_as_at(&path));
        assert!(app.state.deck_review_open());
        let a = folder.0.join("A/models.inc");
        let b = folder.0.join("B/models.inc");
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(&a).unwrap(), MODEL);
        assert_eq!(fs::read_to_string(&b).unwrap(), OTHER);
        let Some(choice) = choice else {
            capture(&mut app, "deck-save-as");
            assert!(!app.state.submit_deck_form());
            assert!(!app.state.finish_deck_review(false));
            assert!(!path.exists());
            assert!(app.state.external_work());
            continue;
        };
        app.state.code.save_as_form.as_mut().unwrap().copy = choice == Links::Copy;
        let saved = app.state.submit_deck_form();
        assert_eq!(saved, choice == Links::Original);
        if choice == Links::Copy {
            let plan = app.state.code.save_as_review.as_mut().unwrap();
            assert!(plan.will_replace());
            plan.replace = true;
        }
        assert!(
            saved || app.state.finish_deck_review(true),
            "{:?}",
            app.state.prompt_text()
        );
        assert_eq!(root(&app).path, path);
        assert_eq!(fs::read_to_string(&a).unwrap(), MODEL);
        app.execute_command_key(ids::RUN_SIMULATION);
        assert_eq!(
            fs::read_to_string(&a).unwrap(),
            if choice == Links::Copy {
                MODEL
            } else {
                CHANGED
            }
        );
        assert_eq!(
            fs::read_to_string(&b).unwrap(),
            if choice == Links::Copy {
                CHANGED
            } else {
                OTHER
            }
        );
        let netlist = dispatched(&mut app.state).unwrap();
        assert!(netlist.contains("3e-14"), "{netlist}");
        assert!(!netlist.contains("5e-14"));
    }
}

/// Save the deck in front as `path`, with copies of the files it includes.
fn save_with_copies(app: &mut RSpiceApp, path: &std::path::Path) {
    fs::create_dir_all(path.parent().expect("a folder")).expect("the new folder");
    assert!(!app.state.save_deck_as_at(path));
    app.state.code.save_as_form.as_mut().expect("the form").copy = true;
    assert!(
        app.state.submit_deck_form(),
        "{:?} {:?}",
        app.state.prompt_text(),
        app.state.code.save_as_form
    );
    assert_eq!(root(app).path, path);
}

/// Undo goes on in the copies a save made of a deck and its includes. A step
/// that changed a file whose include line the save rewrote is gone, and the
/// steps in the other files still undo.
#[test]
fn undo_goes_on_in_the_copies_save_as_made() {
    use rspice_app_code::workbench::documents::netlist_document::{
        OwnedNetlistReplacement, replace_deck_files, undo_netlist_edit,
    };
    const TYPED: &str = ".model dmod d is=4e-14\n";
    for outside in [false, true] {
        let (link, copy) = if outside {
            ("../B/models.inc", "C/dependencies/models.inc")
        } else {
            ("models.inc", "C/models.inc")
        };
        let source = LIB.replace("models.inc", link);
        let (mut app, folder) = setup(&source);
        let held = if outside {
            "B/models.inc"
        } else {
            "A/models.inc"
        };
        include(&mut app, &folder, held, TYPED);
        let id = app.state.code.netlist.decks.first().expect("the deck").id;
        let include_key = |app: &RSpiceApp| {
            let decks = &app.state.code.netlist.decks;
            decks.includes_of(id).next().expect("the include").key()
        };
        let messages = app.state.workbench.messages();
        let key = include_key(&app);
        let edited = source.replace("1k", "2k");
        for step in [
            vec![OwnedNetlistReplacement::dependency(
                key.as_str(),
                TYPED,
                CHANGED.to_owned(),
                1,
            )],
            vec![OwnedNetlistReplacement::root(&source, edited.clone(), 1)],
        ] {
            let state = &mut app.state;
            replace_deck_files(&mut state.model, &mut state.code.netlist, step, messages)
                .expect("the step is made");
        }

        assert!(deck_files::show_deck(
            &mut app.state.model,
            &mut app.state.code.netlist,
            id
        ));
        save_with_copies(&mut app, &folder.0.join("C/main.cir"));

        let undo = |app: &mut RSpiceApp| {
            let state = &mut app.state;
            undo_netlist_edit(&mut state.model, &mut state.code.netlist, messages)
        };
        let undone = undo(&mut app).expect("nothing refuses");
        assert_eq!(undone.is_some(), !outside, "{undone:?}");
        if !outside {
            assert_eq!(root(&app).text.as_str(), source);
        }
        let copied = folder.0.join(copy);
        assert_eq!(fs::read_to_string(&copied).expect("the copy"), CHANGED);
        let state = &mut app.state;
        deck_files::show_include(
            &mut state.model,
            &mut state.code.netlist,
            &mut state.code.netlist_open_documents,
            id,
            &copied,
            messages,
        )
        .expect("the copy's tab");
        assert!(undo(&mut app).expect("nothing refuses").is_some());
        assert_eq!(
            app.state.model.simulation.source.netlist_content.as_str(),
            TYPED
        );
        assert_eq!(undo(&mut app), Ok(None));
    }
}

/// Two included files of one name from different folders are both copied: the
/// second under a name of its own, which its include line then gives.
#[test]
fn save_as_copies_two_includes_of_one_name() {
    let source = "* corners\n.include ../tt/models.lib\n.include \"../ss/Models.lib\"\n\
                  .include dependencies/models_2.lib\nR1 a 0 1k\n.end\n";
    let folder = Folder::new();
    let path = folder.write("A/main.cir", source);
    folder.write("tt/models.lib", ".param tt=1\n");
    folder.write("ss/Models.lib", ".param ss=1\n");
    folder.write("A/dependencies/models_2.lib", ".param own=1\n");
    let mut app = app_with_deck(&path);
    app.state.workbench.activate(Workspace::Netlist);

    save_with_copies(&mut app, &folder.0.join("C/main.cir"));

    let copied = |name: &str| {
        fs::read_to_string(folder.0.join("C/dependencies").join(name))
            .unwrap_or_else(|error| panic!("{name}: {error}"))
    };
    assert_eq!(copied("models.lib"), ".param tt=1\n");
    assert_eq!(copied("Models_3.lib"), ".param ss=1\n");
    assert_eq!(copied("models_2.lib"), ".param own=1\n");
    assert_eq!(
        fs::read_to_string(folder.0.join("C/main.cir")).expect("the deck"),
        source
            .replace("../tt/models.lib", "dependencies/models.lib")
            .replace("../ss/Models.lib", "dependencies/Models_3.lib")
    );
}

#[test]
fn standalone_picker_activates_design_and_recent_waits_for_permission_to_replace_it() {
    use rspice_app_services::services::recent_files::{RecentFile, RecentKind};
    use rspice_app_state::state::{ComponentType, Point, SchematicState};
    let folder = Folder::new();
    let path = folder.write("sheet.rsch", "");
    rspice_app_services::io::save_schematic(&SchematicState::default(), &path, false).unwrap();
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.request_close_project());
    assert!(
        app.state.load_schematic_from_path_with_io(
            &path,
            &rspice_app_services::io::NativeFileWorkflowIo
        )
    );
    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert!(!app.state.platform.project_lifecycle.is_open());
    app.state.model.schematic.with_undo("Place", |sheet| {
        sheet.add_component(ComponentType::Resistor, Point::new(40, 40));
    });
    let recent = RecentFile {
        kind: RecentKind::Schematic,
        path: path.clone(),
        opened_at_unix_ms: 0,
        pinned: false,
        missing: false,
        project_name: String::new(),
    };
    app.open_recent_file(recent.clone());
    assert!(app.state.workbench.confirmation_dialog.visible);
    app.answer_confirmation(ConfirmationResponse::Cancel);
    assert_eq!(app.state.model.schematic.document().components.len(), 1);
    app.open_recent_file(recent);
    app.answer_confirmation(ConfirmationResponse::Yes);
    assert_eq!(app.state.model.schematic.document().components.len(), 1);
    assert!(!app.state.model.schematic.session.is_dirty);
}

#[test]
fn interrupted_session_offers_the_draft_without_overwriting_newer_disk_edits() {
    use std::time::{Duration, Instant};
    let (mut app, folder) = setup(LIB);
    let _guard =
        rspice_app_services::workbench::lifecycle::project_checkpoint::keep_unsaved_checkpoints_in(
            folder.0.join("recovery"),
        );
    let original = folder.0.join("A/main.cir");
    edit(&mut app, &LIB.replace("1k", "2k"));
    include(&mut app, &folder, "A/models.inc", CHANGED);
    let now = Instant::now();
    let context = egui::Context::default();
    let period = Duration::from_secs(60);
    for time in [now, now + period] {
        let refused = app.state.code.deck_drafts.tick(
            &app.state.model,
            &app.state.code.netlist,
            period,
            time,
            &context,
            app.state.workbench.messages(),
        );
        assert_eq!(refused, Vec::<String>::new());
    }
    drop(app);
    folder.write("A/models.inc", OTHER);
    let mut app = app_with_deck(&original);
    let state = &mut app.state;
    let refused = state.code.deck_drafts.tick(
        &state.model,
        &state.code.netlist,
        period,
        now,
        &context,
        state.workbench.messages(),
    );
    assert_eq!(refused, Vec::<String>::new());
    assert!(state.code.deck_drafts.offering());
    state
        .code
        .deck_drafts
        .answer(
            Some(true),
            &mut state.model,
            &mut state.code.netlist,
            &mut state.code.netlist_open_documents,
            &mut state.runs,
            state.workbench.messages(),
        )
        .unwrap();
    let deck = state.code.netlist.decks.first_snapshot().unwrap();
    assert!(deck.root.dirty && deck.root.text.contains("2k"));
    let inc = &deck.includes[0];
    assert!(inc.dirty && inc.disk_change.is_some());
    assert_eq!(inc.text, CHANGED);
    app.execute_command_key(ProjectCommand::Save.key());
    assert_eq!(fs::read_to_string(original).unwrap(), LIB);
    assert_eq!(
        fs::read_to_string(folder.0.join("A/models.inc")).unwrap(),
        OTHER
    );
}

#[test]
fn a_worker_rechecks_bytes_and_stop_before_saving_writes_nothing() {
    for stop in [true, false] {
        let (mut app, folder) = setup(SOURCE);
        let path = folder.0.join("A/main.cir");
        let hold = app.simulation_controller.hold_next_deck_run_preparation();
        edit(&mut app, EDIT);
        app.execute_command_key(ids::RUN_SIMULATION);
        assert!(root(&app).pending_save.is_some() && root(&app).disk.is_some());
        if stop {
            app.execute_command_key(ids::STOP_SIMULATION);
        } else {
            fs::write(&path, SOURCE.replace("1k", "30k")).unwrap();
        }
        let before = fs::read(&path).unwrap();
        drop(hold.release);
        let _ = hold.ended.recv();
        frame(&themed_context(), &mut app, DESKTOP);
        assert_eq!(fs::read(path).unwrap(), before);
        assert!(root(&app).pending_save.is_none() && root(&app).dirty);
        assert_eq!(root(&app).disk_change.is_some(), !stop);
        assert!(!app.state.model.simulation.execution.trigger_simulation);
        assert_eq!(
            app.state
                .model
                .simulation
                .retained
                .executed_decks
                .iter()
                .count(),
            0
        );
    }
}

#[test]
fn save_as_uses_the_edited_folder_and_file_name_and_preserves_the_source() {
    let (mut app, folder) = setup(LIB);
    assert!(!app.state.save_deck_as());
    let source = folder.0.join("A/main.cir");
    let destination = folder.0.join("B/renamed filter.cir");
    assert!(
        !app.state.submit_deck_form(),
        "the original path is not a new copy"
    );
    let form = app.state.code.save_as_form.as_mut().unwrap();
    assert!(form.error.is_some());
    form.name = "../outside.cir".into();
    assert!(!app.state.submit_deck_form());
    let form = app.state.code.save_as_form.as_mut().unwrap();
    form.folder = destination.parent().unwrap().display().to_string();
    form.name = "renamed filter.cir".into();
    form.copy = false;
    assert!(app.state.submit_deck_form());
    assert!(destination.is_file());
    assert_eq!(root(&app).path, destination);
    assert_eq!(fs::read_to_string(source).unwrap(), LIB);
    assert!(!app.state.deck_review_open());
}

#[test]
fn save_as_aligns_fields_and_selects_only_the_file_stem() {
    use super::veriloga_import::named;
    use crate::workbench::app::veriloga_design_tests::frame_with;
    for size in [DESKTOP, egui::vec2(800.0, 600.0)] {
        let (mut app, _folder) = setup(LIB);
        assert!(!app.state.save_deck_as());
        let ctx = themed_context();
        for _ in 0..3 {
            frame(&ctx, &mut app, size);
        }
        let output = frame(&ctx, &mut app, size);
        let rect = |label| named(&output, label).unwrap_or_else(|| panic!("Missing {label}"));
        let folder = rect("Folder");
        let name = rect("File name");
        let browse = rect("Browse…");
        let copy = rect("Copy included files");
        let aligned = |a: f32, b: f32| {
            assert!(
                (a - b).abs() <= 1.0,
                "{a} vs {b} · {folder:?} {browse:?} {name:?} {copy:?}"
            )
        };
        aligned(folder.left(), name.left());
        aligned(folder.center().y, browse.center().y);
        aligned(browse.right(), name.right());
        aligned(copy.left(), name.left());
        frame_with(&ctx, &mut app, size, vec![egui::Event::Text("new".into())]);
        assert_eq!(
            app.state.code.save_as_form.as_ref().unwrap().name,
            "new.cir"
        );
    }
}

#[test]
fn copy_and_replace_are_separate_actions_in_the_save_dialog() {
    use super::veriloga_import::click;
    for action in ["Cancel", "Replace", "Keep links"] {
        let (mut app, folder) = setup(LIB);
        include(&mut app, &folder, "A/models.inc", CHANGED);
        let path = folder.0.join("B/main.cir");
        let dest = folder.0.join("B/models.inc");
        assert!(!app.state.save_deck_as());
        let form = app.state.code.save_as_form.as_mut().unwrap();
        assert_eq!(form.name, "main.cir");
        form.folder = path.parent().unwrap().display().to_string();
        let ctx = themed_context();
        if action == "Keep links" {
            click(&ctx, &mut app, "Copy included files");
            assert!(!app.state.code.save_as_form.as_ref().unwrap().copy);
            click(&ctx, &mut app, "Save");
        } else {
            click(&ctx, &mut app, "Save");
            assert!(app.state.deck_review_open());
            assert!(!path.exists());
            assert_eq!(fs::read_to_string(&dest).unwrap(), OTHER);
            let plan = app.state.code.save_as_review.as_mut().unwrap();
            assert_eq!(plan.replacements().collect::<Vec<_>>(), [dest.as_path()]);
            let accepted = action == "Replace";
            plan.replace = accepted;
            assert_eq!(app.state.finish_deck_review(accepted), accepted);
            if action == "Cancel" {
                assert!(app.state.code.save_as_form.is_some());
                click(&ctx, &mut app, "Cancel");
            }
        }
        assert!(!app.state.deck_review_open());
        assert_eq!(path.exists(), action != "Cancel");
        assert_eq!(
            fs::read_to_string(&dest).unwrap(),
            if action == "Replace" { CHANGED } else { OTHER }
        );
        assert_eq!(
            fs::read_to_string(folder.0.join("A/models.inc")).unwrap(),
            MODEL
        );
    }
}

#[test]
fn save_as_fails_before_publishing_if_the_destination_changed_during_review() {
    let (mut app, folder) = setup(LIB);
    include(&mut app, &folder, "A/models.inc", CHANGED);
    let path = folder.0.join("B/main.cir");
    assert!(!app.state.save_deck_as_at(&path));
    assert!(!app.state.submit_deck_form());
    let changed = folder.write("B/models.inc", "newer\n");
    let review = app.state.code.save_as_review.as_mut().unwrap();
    review.choice = Some(Links::Copy);
    review.replace = true;
    assert!(!app.state.finish_deck_review(true));
    assert!(!path.exists());
    assert_eq!(fs::read_to_string(changed).unwrap(), "newer\n");
    assert_eq!(root(&app).path, folder.0.join("A/main.cir"));
    assert!(app.state.external_work());
}

/// The root's publication alone is blocked by holding its file open
/// without leave to replace it, which only Windows enforces.
#[cfg(windows)]
#[test]
fn save_as_rolls_back_dependencies_if_the_root_cannot_publish() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let (mut app, folder) = setup(LIB);
    include(&mut app, &folder, "A/models.inc", CHANGED);
    let path = folder.write("B/main.cir", "existing root\n");
    assert!(!app.state.save_deck_as_at(&path));
    assert!(!app.state.submit_deck_form());
    let review = app.state.code.save_as_review.as_mut().unwrap();
    assert!(review.will_replace());
    review.replace = true;
    // Only root publication is blocked, after the dependency was replaced:
    // FILE_SHARE_READ lets the root be read and backed up, never replaced.
    let held = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    assert!(!app.state.finish_deck_review(true));
    drop(held);
    assert_eq!(fs::read_to_string(&path).unwrap(), "existing root\n");
    assert_eq!(
        fs::read_to_string(folder.0.join("B/models.inc")).unwrap(),
        OTHER
    );
    assert_eq!(
        fs::read_to_string(folder.0.join("A/models.inc")).unwrap(),
        MODEL
    );
    assert_eq!(root(&app).path, folder.0.join("A/main.cir"));
    assert!(app.state.external_work());
}

/// The name of a file another process staged beside `main.cir` for
/// `purpose`, as a save names it.
fn staged_by_another(count: u32, purpose: &str) -> String {
    format!(
        "A/.main.cir.{}-{count}.{purpose}",
        std::process::id().wrapping_add(1)
    )
}

/// A deck that changed on disk under its edits is all a save leaves unsaved:
/// the other deck and the project are written, and the reader is told of the
/// one that is not.
#[test]
fn a_deck_changed_on_disk_holds_back_neither_another_deck_nor_the_project() {
    let (mut app, folder) = setup(SOURCE);
    let main = folder.0.join("A/main.cir");
    edit(&mut app, EDIT);
    let other = folder.write("A/other.cir", SOURCE);
    assert!(app.state.open_deck_at(&other, false));
    edit(&mut app, EDIT);
    let external = SOURCE.replace("1k", "10k");
    fs::write(&main, &external).unwrap();
    let project = &mut app.state.model.workspace.content.project;
    project.rename("renamed").expect("a valid name");

    app.execute_command_key(ProjectCommand::Save.key());

    assert_eq!(fs::read_to_string(&main).unwrap(), external, "left alone");
    assert_eq!(fs::read_to_string(&other).unwrap(), EDIT, "written");
    let saved =
        rspice_app_services::io::load_project_file(&folder.0.join("review.rspiceproj")).unwrap();
    assert_eq!(saved.file.workspace.project.name(), "renamed", "and saved");
    let notices = super::notices_said(&mut app);
    assert!(
        notices
            .iter()
            .any(|(title, why)| title == "File not saved"
                && why.contains("main.cir changed on disk")),
        "{notices:?}"
    );
    assert!(app.state.external_work(), "main.cir is still unsaved");
}

/// Staging files a save that crashed left beside the deck hold no lock and
/// do not block saving it: the deck is written and they are gone.
#[test]
fn a_staging_file_left_by_a_crash_does_not_block_saving() {
    let (mut app, folder) = setup(SOURCE);
    let path = folder.0.join("A/main.cir");
    let leftovers = [
        folder.write("A/.main.cir.saving", "left by a crash"),
        folder.write(&staged_by_another(7, "saving"), "left by a crash"),
    ];
    edit(&mut app, EDIT);

    app.execute_command_key(ProjectCommand::Save.key());

    assert_eq!(fs::read_to_string(&path).unwrap(), EDIT);
    assert!(!root(&app).dirty);
    for leftover in leftovers {
        assert!(!leftover.exists(), "{}", leftover.display());
    }
}

/// A staging file another writer holds, locked, is left alone; the save
/// goes on under a name of its own.
#[test]
fn a_staging_file_another_writer_holds_is_left_alone() {
    let (mut app, folder) = setup(SOURCE);
    let path = folder.0.join("A/main.cir");
    let held = folder.write(&staged_by_another(7, "saving"), "another writer's");
    let writer = fs::File::open(&held).unwrap();
    writer.lock().unwrap();
    edit(&mut app, EDIT);

    app.execute_command_key(ProjectCommand::Save.key());

    assert_eq!(fs::read_to_string(&path).unwrap(), EDIT);
    assert!(!root(&app).dirty);
    drop(writer);
    assert_eq!(fs::read_to_string(&held).unwrap(), "another writer's");
}

/// A backup an interrupted Save As left beside the deck is removed when
/// the deck still holds its bytes; one holding other bytes may be the only
/// copy of the file, so it is kept and named once.
#[test]
fn a_backup_left_by_an_interrupted_save_as_is_kept_unless_the_file_holds_it() {
    let (mut app, folder) = setup(SOURCE);
    let path = folder.0.join("A/main.cir");
    let same = folder.write(&staged_by_another(1, "before-save-as"), SOURCE);
    let only = folder.write(&staged_by_another(2, "before-save-as"), "the only copy\n");
    edit(&mut app, EDIT);

    app.execute_command_key(ProjectCommand::Save.key());

    assert_eq!(fs::read_to_string(&path).unwrap(), EDIT);
    assert!(!same.exists());
    assert_eq!(fs::read_to_string(&only).unwrap(), "the only copy\n");
    let state = &mut app.state;
    let mut look = || {
        deck_files::check_disk(
            &mut state.model,
            &mut state.code.netlist,
            &mut state.code.disk_looks,
            state.workbench.messages(),
        )
    };
    assert_eq!(
        look(),
        vec![format!(
            "A backup from an interrupted Save As was kept: {}.",
            path.with_file_name(only.file_name().unwrap()).display()
        )]
    );
    assert_eq!(look(), Vec::<String>::new(), "it is named once");
}

#[test]
fn run_saves_only_includes_the_current_deck_reads() {
    let (mut app, folder) = setup(LIB);
    let unrelated = folder.write("A/spare.inc", "untouched");
    include(&mut app, &folder, "A/spare.inc", "dirty");
    include(&mut app, &folder, "A/models.inc", CHANGED);
    app.execute_command_key(ids::RUN_SIMULATION);
    assert_eq!(fs::read_to_string(unrelated).unwrap(), "untouched");
    assert_eq!(
        fs::read_to_string(folder.0.join("A/models.inc")).unwrap(),
        CHANGED
    );
    assert!(app.state.external_work());
}

mod native;
