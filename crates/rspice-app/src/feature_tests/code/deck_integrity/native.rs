//! File saves through the native task queue and the real frame pump.

use super::*;
use std::io::Write as _;

fn until_ready(app: &mut RSpiceApp, ready: impl Fn(&RSpiceApp) -> bool) {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(60);
    let ctx = themed_context();
    while !ready(app) {
        assert!(Instant::now() < deadline, "file worker did not finish");
        frame(&ctx, app, DESKTOP);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Whether no file a save stages is left beside `path`.
fn nothing_staged_beside(path: &std::path::Path) -> bool {
    let prefix = format!(".{}.", path.file_name().unwrap().to_string_lossy());
    fs::read_dir(path.parent().unwrap()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(&prefix)
    })
}

#[test]
fn native_save_all_keeps_editing_and_close_cannot_discard_a_newer_revision() {
    let (mut app, folder) = setup(SOURCE);
    edit(&mut app, EDIT);
    let path = folder.0.join("A/main.cir");
    deck_files::read_decks_away_here();
    app.execute_command_key(ProjectCommand::CloseProject.key());
    let blocked = deck_files::hold_next_file_task();
    let start = std::time::Instant::now();
    app.answer_confirmation(ConfirmationResponse::Yes);
    let _ = writeln!(
        std::io::stderr(),
        "Save All dispatch while storage blocked {:?}",
        start.elapsed()
    );
    assert!(app.state.code.file_save.is_some());
    assert!(root(&app).pending_save.is_some());
    let newer = EDIT.replace("2k", "3k");
    edit(&mut app, &newer);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    app.execute_command_key(ShellCommand::Exit.key());
    assert!(!app.state.shell.exit_requested);
    assert_eq!(root(&app).text.as_str(), newer);
    assert_eq!(fs::read_to_string(&path).unwrap(), SOURCE);
    drop(blocked);
    until_ready(&mut app, |app| app.state.code.file_save.is_none());
    assert!(app.state.platform.project_lifecycle.is_open());
    assert!(app.state.workbench.confirmation_dialog.visible);
    assert_eq!(fs::read_to_string(&path).unwrap(), EDIT);
    assert!(root(&app).dirty && root(&app).pending_save.is_none());
    app.answer_confirmation(ConfirmationResponse::Yes);
    until_ready(&mut app, |app| {
        !app.state.platform.project_lifecycle.is_open()
    });
    assert_eq!(fs::read_to_string(&path).unwrap(), newer);
}

#[test]
fn native_save_rechecks_an_external_same_metadata_change_during_a_blocked_write() {
    let (mut app, folder) = setup(SOURCE);
    let path = folder.0.join("A/main.cir");
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    edit(&mut app, EDIT);
    deck_files::read_decks_away_here();
    let blocked = deck_files::hold_next_file_task();
    app.execute_command_key(ProjectCommand::Save.key());
    assert!(app.state.code.file_save.is_some());
    let external = SOURCE.replace("1k", "8k");
    fs::write(&path, &external).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    drop(blocked);
    until_ready(&mut app, |app| app.state.code.file_save.is_none());
    assert!(root(&app).dirty && root(&app).disk_change.is_some());
    assert_eq!(fs::read_to_string(&path).unwrap(), external);
    assert!(nothing_staged_beside(&path));
}

#[test]
fn native_save_as_rechecks_the_editor_and_cancels_before_publication() {
    let (mut app, folder) = setup(LIB);
    let path = folder.0.join("C/main.cir");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    deck_files::read_decks_away_here();
    let blocked = deck_files::hold_next_file_task();
    assert!(!app.state.save_deck_as());
    assert!(app.state.code.save_as_task.is_some());
    assert!(app.state.code.save_as_form.is_none());
    drop(blocked);
    until_ready(&mut app, |app| app.state.code.save_as_form.is_some());
    app.state.code.save_as_form.as_mut().unwrap().folder =
        path.parent().unwrap().display().to_string();
    let blocked = deck_files::hold_next_file_task();
    app.state.submit_deck_form();
    app.state.code.save_as_task.as_ref().unwrap().cancel();
    drop(blocked);
    until_ready(&mut app, |app| app.state.code.save_as_task.is_none());
    assert!(!path.exists());
    assert!(!path.with_file_name("models.inc").exists());
    let blocked = deck_files::hold_next_file_task();
    app.state.submit_deck_form();
    edit(&mut app, &LIB.replace("1k", "9k"));
    drop(blocked);
    until_ready(&mut app, |app| app.state.code.save_as_task.is_none());
    assert_eq!(root(&app).path, folder.0.join("A/main.cir"));
    assert!(root(&app).dirty && root(&app).text.contains("9k"));
    assert_eq!(fs::read_to_string(&path).unwrap(), LIB);
    assert_eq!(
        fs::read_to_string(path.with_file_name("models.inc")).unwrap(),
        MODEL
    );
}

#[cfg(windows)]
#[test]
fn native_run_cannot_publish_over_a_locked_deck() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let (mut app, folder) = setup(SOURCE);
    let path = folder.0.join("A/main.cir");
    edit(&mut app, EDIT);
    deck_files::read_decks_away_here();
    // FILE_SHARE_READ allows preflight but denies replacement.
    let locked = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    app.execute_command_key(ids::RUN_SIMULATION);
    until_ready(&mut app, |app| app.state.runs.preparing_deck.is_none());
    drop(locked);
    assert!(root(&app).dirty && root(&app).pending_save.is_none());
    assert_eq!(fs::read_to_string(&path).unwrap(), SOURCE);
    assert!(nothing_staged_beside(&path));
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
fn native_check_and_run_resolve_nested_includes_off_the_frame_and_use_exact_edits() {
    let (mut app, folder) = setup(LIB);
    folder.write("A/models.inc", ".include lib/nested.inc\n");
    let nested = folder.write("A/lib/nested.inc", MODEL);
    include(&mut app, &folder, "A/lib/nested.inc", CHANGED);
    deck_files::read_decks_away_here();
    app.execute_command_key(ids::CHECK_AND_NETLIST);
    until_ready(&mut app, |app| app.state.runs.preparing_deck.is_none());
    assert_eq!(fs::read_to_string(&nested).unwrap(), MODEL);
    assert!(app.state.external_work());
    let blocked = deck_files::hold_next_file_task();
    let start = std::time::Instant::now();
    app.execute_command_key(ids::RUN_SIMULATION);
    let _ = writeln!(
        std::io::stderr(),
        "Run dispatch while storage blocked {:?}",
        start.elapsed()
    );
    frame(&themed_context(), &mut app, DESKTOP);
    assert!(app.state.runs.preparing_deck.is_some());
    assert_eq!(fs::read_to_string(&nested).unwrap(), MODEL);
    drop(blocked);
    until_ready(&mut app, |app| app.state.runs.preparing_deck.is_none());
    assert_eq!(fs::read_to_string(nested).unwrap(), CHANGED);
    assert!(!app.state.external_work());
    assert!(
        app.state.runs.manual_run.pending.is_some() || app.state.runs.manual_run.newest().is_some()
    );
}

#[test]
fn native_recovery_preserves_conflicts_and_cannot_revive_a_discarded_checkpoint() {
    use std::time::{Duration, Instant};
    let (mut app, folder) = setup(LIB);
    let cache = folder.0.join("recovery");
    let _guard =
        rspice_app_services::workbench::lifecycle::project_checkpoint::keep_unsaved_checkpoints_in(
            cache.clone(),
        );
    let original = folder.0.join("A/main.cir");
    let ctx = themed_context();
    let now = Instant::now();
    let period = Duration::from_secs(60);
    deck_files::read_decks_away_here();
    edit(&mut app, &LIB.replace("1k", "3k"));
    include(&mut app, &folder, "A/models.inc", CHANGED);
    let tick = |app: &mut RSpiceApp, time| {
        app.state
            .code
            .deck_drafts
            .tick(
                &app.state.code.netlist.decks,
                period,
                time,
                &ctx,
                app.state.workbench.messages(),
            )
            .unwrap();
    };
    let drafts = || {
        fs::read_dir(cache.join("deck-drafts"))
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|dir| fs::read_dir(dir.path()).into_iter().flatten().flatten())
            .filter(|entry| entry.path().extension().is_some_and(|e| e == "json"))
            .count()
    };
    tick(&mut app, now);
    let blocked = deck_files::hold_next_file_task();
    let start = Instant::now();
    tick(&mut app, now + period);
    let _ = writeln!(
        std::io::stderr(),
        "Draft dispatch while storage blocked {:?}",
        start.elapsed()
    );
    assert_eq!(drafts(), 0);
    drop(blocked);
    let deadline = Instant::now() + period;
    while drafts() == 0 {
        assert!(Instant::now() < deadline);
        tick(&mut app, now + period);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(drafts(), 1);
    *app.state.code.deck_drafts = Default::default();
    // Remove only editor state to model a subsequent launch.
    let clean = deck_files::read_file(&original, app.state.workbench.messages()).unwrap();
    let decks = &mut app.state.code.netlist.decks;
    let mut deck = decks
        .first()
        .map(|deck| deck.id)
        .and_then(|id| decks.remove(id))
        .unwrap();
    deck.root = clean;
    deck.includes.clear();
    decks.put(deck);
    folder.write("A/models.inc", OTHER);
    while !app.state.code.deck_drafts.offering() {
        assert!(Instant::now() < deadline);
        tick(&mut app, now);
        std::thread::sleep(Duration::from_millis(2));
    }
    let blocked = deck_files::hold_next_file_task();
    let state = &mut app.state;
    state
        .code
        .deck_drafts
        .answer(
            Some(true),
            &mut state.model,
            &mut state.code.netlist,
            &mut state.code.netlist_open_documents,
            state.workbench.messages(),
        )
        .unwrap();
    assert!(!root(&app).dirty);
    drop(blocked);
    while !root(&app).dirty {
        assert!(Instant::now() < deadline);
        let state = &mut app.state;
        state
            .code
            .deck_drafts
            .poll_recovery(
                &mut state.model,
                &mut state.code.netlist,
                &mut state.code.netlist_open_documents,
                state.workbench.messages(),
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(2));
    }
    let deck = app.state.code.netlist.decks.first_snapshot().unwrap();
    assert!(deck.root.text.contains("3k"));
    assert_eq!(deck.includes[0].text, CHANGED);
    assert!(deck.includes[0].disk_change.is_some());
    assert_eq!(fs::read_to_string(&original).unwrap(), LIB);
    assert_eq!(
        fs::read_to_string(folder.0.join("A/models.inc")).unwrap(),
        OTHER
    );
    tick(&mut app, now);
    let blocked = deck_files::hold_next_file_task();
    tick(&mut app, now + period);
    app.state.code.deck_drafts.discard_owned();
    assert_eq!(drafts(), 0);
    drop(blocked);
    tick(&mut app, now + period);
    assert_eq!(drafts(), 0);
}

#[test]
fn native_queued_run_drops_a_changed_revision_while_waiting_for_a_compile() {
    let (mut app, folder) = setup(SOURCE);
    deck_files::read_decks_away_here();
    let compiling = rspice_app_runs::workbench::waiting::hold_compiling();
    let blocked = deck_files::hold_next_file_task();
    app.execute_command_key(ids::RUN_SIMULATION);
    assert!(!app.state.runs.waiting.is_empty());
    edit(&mut app, EDIT);
    drop(compiling);
    frame(&themed_context(), &mut app, DESKTOP);
    assert!(app.state.runs.waiting.is_empty());
    drop(blocked);
    assert!(root(&app).dirty);
    assert_eq!(
        fs::read_to_string(folder.0.join("A/main.cir")).unwrap(),
        SOURCE
    );
    assert!(!app.state.model.simulation.execution.trigger_simulation);
}

#[test]
fn native_queued_run_rechecks_a_stable_source_after_a_compile() {
    let (mut app, folder) = setup(SOURCE);
    edit(&mut app, EDIT);
    deck_files::read_decks_away_here();
    let compiling = rspice_app_runs::workbench::waiting::hold_compiling();
    let blocked = deck_files::hold_next_file_task();
    app.execute_command_key(ids::RUN_SIMULATION);
    assert!(!app.state.runs.waiting.is_empty());
    drop(compiling);
    frame(&themed_context(), &mut app, DESKTOP);
    assert!(!app.state.runs.waiting.is_empty());
    assert_eq!(
        fs::read_to_string(folder.0.join("A/main.cir")).unwrap(),
        SOURCE
    );
    drop(blocked);
    until_ready(&mut app, |app| {
        app.state.runs.waiting.is_empty() && app.state.runs.preparing_deck.is_none()
    });
    assert_eq!(
        fs::read_to_string(folder.0.join("A/main.cir")).unwrap(),
        EDIT
    );
    assert!(!root(&app).dirty);
}

/// Compare inline dispatch and desktop dispatch using the same file logic.
/// Measure dispatch only. The separate blocked-worker tests exercise
/// progress during a storage stall.
#[test]
#[ignore = "manual file timing on a large nested include tree"]
fn native_nested_file_timings() {
    use std::time::{Duration, Instant};
    let (mut app, folder) = setup(LIB);
    let _guard =
        rspice_app_services::workbench::lifecycle::project_checkpoint::keep_unsaved_checkpoints_in(
            folder.0.join("recovery"),
        );
    let padding = format!("* {}\n", "r".repeat(1024)).repeat(256);
    let root = format!("{}{}", &padding.repeat(4), LIB);
    write_timing_tree(&folder, &padding);
    let ctx = themed_context();
    for mode in ["inline", "worker"] {
        if mode == "worker" {
            deck_files::read_decks_away_here();
        }
        let mut times = Vec::new();
        for iteration in 0..3 {
            let target = folder.0.join(format!("{mode}-{iteration}/main.cir"));
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            edit(&mut app, &format!("* {mode} {iteration}\n{root}"));
            let now = Instant::now();
            let deck = &app.state.code.netlist.decks;
            app.state
                .code
                .deck_drafts
                .tick(
                    deck,
                    Duration::from_secs(1),
                    now,
                    &ctx,
                    app.state.workbench.messages(),
                )
                .unwrap();
            let start = Instant::now();
            app.state
                .code
                .deck_drafts
                .tick(
                    deck,
                    Duration::from_secs(1),
                    now + Duration::from_secs(1),
                    &ctx,
                    app.state.workbench.messages(),
                )
                .unwrap();
            let draft = start.elapsed();
            let start = Instant::now();
            app.execute_command_key(ProjectCommand::Save.key());
            let save = start.elapsed();
            while app.state.code.file_save.is_some() || app.state.shell.project_save.is_some() {
                assert!(start.elapsed() < Duration::from_secs(60));
                app.state.poll_external_save();
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!app.state.external_work());
            app.state.code.deck_drafts.discard_owned();
            let start = Instant::now();
            app.state.save_deck_as_at(&target);
            let plan = start.elapsed();
            while app.state.code.save_as_task.is_some() {
                assert!(start.elapsed() < Duration::from_secs(60));
                app.state.poll_deck_save_as();
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(app.state.code.save_as_form.is_some());
            let start = Instant::now();
            app.state.submit_deck_form();
            let publish = start.elapsed();
            while app.state.code.save_as_task.is_some() {
                assert!(start.elapsed() < Duration::from_secs(60));
                app.state.poll_deck_save_as();
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(super::root(&app).path, target);
            assert_eq!(
                fs::read_to_string(target.with_file_name("lib").join("more/n0.inc")).unwrap(),
                format!("{MODEL}{padding}")
            );
            times.push([draft, save, plan, publish]);
        }
        let _ = writeln!(
            std::io::stderr(),
            "{mode} dispatch only [draft, Save All, Save As plan, Save As publish] {times:?}"
        );
    }
}

#[test]
fn native_save_all_commits_inline_edits_before_and_after_the_worker() {
    use rspice_app_design::workbench::design::inspector::inline_instance::{
        begin_edit, update_edit,
    };
    use rspice_app_services::workbench::lifecycle::project_lifecycle::SaveScope;
    use rspice_app_state::state::{ComponentType, Point};
    use rspice_app_workbench::workbench::state::console_views::InlineEditField;
    let (mut app, folder) = setup(SOURCE);
    edit(&mut app, EDIT);
    app.state.workbench.activate(Workspace::Design);
    let id = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::origin());
    app.state.model.schematic.init_undo_history();
    assert!(begin_edit(&mut app.design_cx(), id, InlineEditField::Value));
    update_edit(&mut app.design_cx(), "12k".to_owned());
    deck_files::read_decks_away_here();
    let blocked = deck_files::hold_next_file_task();
    let _ = app.state.save_project_scope(SaveScope::AllDocuments);
    assert!(app.state.code.file_save.is_some());
    assert_eq!(
        app.state.model.schematic.document().components[0].value,
        "12k"
    );
    assert_eq!(
        fs::read_to_string(folder.0.join("A/main.cir")).unwrap(),
        SOURCE
    );
    assert!(begin_edit(&mut app.design_cx(), id, InlineEditField::Value));
    update_edit(&mut app.design_cx(), "27k".to_owned());
    drop(blocked);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while app.state.code.file_save.is_some() || app.state.shell.project_save.is_some() {
        assert!(std::time::Instant::now() < deadline);
        let _ = app.state.poll_external_save();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(
        app.state.model.schematic.document().components[0].value,
        "27k"
    );
    assert_eq!(
        fs::read_to_string(folder.0.join("A/main.cir")).unwrap(),
        EDIT
    );
}

fn write_timing_tree(folder: &Folder, padding: &str) {
    folder.write(
        "A/models.inc",
        (0..8)
            .map(|i| format!(".include lib/m{i}.inc\n"))
            .collect::<String>(),
    );
    for i in 0..8 {
        folder.write(
            &format!("A/lib/m{i}.inc"),
            format!(".include more/n{i}.inc\n{padding}"),
        );
        let model = if i == 0 { MODEL } else { "" };
        folder.write(&format!("A/lib/more/n{i}.inc"), format!("{model}{padding}"));
    }
}

/// Dispatch, slowest synchronous poll and wall clock through the save or
/// the handoff to the solver. Neither paints nor solve time are included.
#[test]
#[ignore = "manual desktop timings for a real project and nested includes"]
fn native_project_and_run_timings() {
    use crate::workbench::features;
    use rspice_app_code::workbench::code::{SourceFeature, deck_run};
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{self, SaveScope};
    use rspice_app_state::state::{ProjectDeck, StoredDeck, TextEncoding};
    use std::time::{Duration, Instant};

    let padding = format!("* {}\n", "r".repeat(1024)).repeat(256);
    let source = format!("{}{}", padding.repeat(4), LIB);
    let create = || {
        let (app, folder) = setup(&source);
        write_timing_tree(&folder, &padding);
        (app, folder)
    };
    // Open the test inputs before enabling worker dispatch for this thread.
    let mut runs = Vec::new();
    for tab in ["include", "root"] {
        for cached in [false, true] {
            for iteration in 0..3 {
                let (mut run, dir) = create();
                let changed = format!("* Run {iteration}\n{source}");
                let nested = format!("{CHANGED}{padding}");
                edit(&mut run, &changed);
                include(&mut run, &dir, "A/lib/more/n0.inc", &nested);
                if tab == "root" {
                    let deck_id = run
                        .state
                        .code
                        .netlist
                        .decks
                        .first()
                        .expect("a deck is open")
                        .id;
                    deck_files::show_deck(
                        &mut run.state.model,
                        &mut run.state.code.netlist,
                        deck_id,
                    );
                }
                if cached {
                    // Establish current diagnostics without changing disk bytes.
                    run.execute_command_key(ids::CHECK_AND_NETLIST);
                    assert!(
                        run.state
                            .prompt_text()
                            .unwrap_or_default()
                            .contains("checked")
                    );
                    assert!(run.state.external_work());
                }
                runs.push((run, dir, tab, cached, iteration, changed, nested));
            }
        }
    }
    let (mut app, folder) = create();
    deck_files::read_decks_away_here();
    rspice_app_runs::simulation::controller::prepare_deck_runs_away_here();

    for (mut run, dir, tab, cached, iteration, changed, nested) in runs {
        let start = Instant::now();
        run.execute_command_key(ids::RUN_SIMULATION);
        let dispatch = start.elapsed();
        let mut peak = [Duration::ZERO; 3];
        while let Some(preparing) = run.state.runs.preparing_deck.as_ref() {
            let disk = preparing.disk.is_some();
            assert!(start.elapsed() < Duration::from_secs(120));
            std::thread::sleep(Duration::from_millis(1));
            let poll = Instant::now();
            deck_run::poll_deck_run(&mut features::cx::<SourceFeature>(&mut run));
            let elapsed = poll.elapsed();
            let phase = if disk {
                0
            } else if run.state.runs.preparing_deck.is_some() {
                1
            } else {
                2
            };
            peak[phase] = peak[phase].max(elapsed);
        }
        let _ = writeln!(
            std::io::stderr(),
            "Run {tab} cached={cached} {iteration} dispatch {dispatch:?} peak polls [disk, preparing, final] {peak:?} total {:?}",
            start.elapsed()
        );
        assert!(
            run.state.model.simulation.execution.trigger_simulation,
            "{:?}",
            run.state.prompt_text()
        );
        assert_eq!(
            fs::read(dir.0.join("A/main.cir")).unwrap(),
            changed.as_bytes()
        );
        assert_eq!(
            fs::read(dir.0.join("A/lib/more/n0.inc")).unwrap(),
            nested.as_bytes()
        );
        assert!(!run.state.external_work());
    }

    let project = folder.0.join("review.rspiceproj");
    let mut saved = fs::read(&project).unwrap();
    let mut expected = source.clone();
    let mut revision = 0;
    for (mode, external, embedded) in [
        ("external-only", true, None),
        ("project-only", false, Some("")),
        ("combined", true, Some("")),
        ("project-1MiB", false, Some(source.as_str())),
        ("combined-1MiB", true, Some(source.as_str())),
    ] {
        for iteration in 0..3 {
            revision += 1;
            if external {
                expected = format!("* Save {revision}\n{source}");
                edit(&mut app, &expected);
            }
            if let Some(body) = embedded {
                let content = &mut app.state.model.workspace.content;
                content.decks.retain(|d| d.stored_deck().is_none());
                content.decks.push(ProjectDeck::stored(StoredDeck {
                    name: "embedded.cir".to_owned(),
                    text: format!("* revision {revision}\n{body}{SOURCE}").into(),
                    encoding: TextEncoding::Utf8,
                    files: Vec::new(),
                }));
                content.decks_dirty = true;
            }
            let scope = SaveScope::AllDocuments;
            assert_eq!(
                project_lifecycle::nothing_to_save(&app.state),
                embedded.is_none()
            );
            let start = Instant::now();
            let _ = app.state.save_project_scope(scope);
            let dispatch = start.elapsed();
            let mut peak = Duration::ZERO;
            while app.state.code.file_save.is_some() || app.state.shell.project_save.is_some() {
                assert!(start.elapsed() < Duration::from_secs(120));
                std::thread::sleep(Duration::from_millis(1));
                let poll = Instant::now();
                let _ = app.state.poll_external_save();
                peak = peak.max(poll.elapsed());
            }
            let elapsed = start.elapsed();
            let bytes = fs::read(&project).unwrap();
            let _ = writeln!(
                std::io::stderr(),
                "{mode} {iteration} project {} bytes dispatch {dispatch:?} peak poll {peak:?} total {elapsed:?}",
                bytes.len()
            );
            assert_eq!(
                saved != bytes,
                embedded.is_some(),
                "{:?}",
                app.state.prompt_text()
            );
            saved = bytes;
            assert!(project_lifecycle::nothing_to_save(&app.state));
            assert!(!app.state.external_work());
            assert_eq!(
                fs::read(folder.0.join("A/main.cir")).unwrap(),
                expected.as_bytes()
            );
        }
    }
}

mod canonical {
    use super::*;
    use rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome;
    use rspice_app_services::workbench::lifecycle::{
        project_checkpoint::{self, ProjectCheckpointReason},
        project_lifecycle::{self, SaveScope},
    };
    use rspice_project::lifecycle::SaveContinuationEvent;
    use std::time::{Duration, Instant};

    fn rename(app: &mut RSpiceApp, name: &str) {
        let content = &mut app.state.model.workspace.content;
        content.project.rename(name).unwrap();
        content.project_metadata_dirty = true;
    }

    fn on_disk(folder: &Folder) -> String {
        rspice_app_services::io::load_project_file(&folder.0.join("review.rspiceproj"))
            .unwrap()
            .file
            .workspace
            .project
            .name()
            .to_owned()
    }

    fn start(app: &mut RSpiceApp) {
        assert!(
            matches!(
                app.state.save_project_scope(SaveScope::AllDocuments),
                SaveRequestOutcome::CanonicalPending(_)
            ),
            "{:?}",
            app.state.prompt_text()
        );
        assert!(app.state.shell.project_save.is_some());
        assert!(app.state.platform.project_lifecycle.operation_in_progress());
    }

    fn land(app: &mut RSpiceApp) -> SaveContinuationEvent {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            assert!(Instant::now() < deadline);
            if let Some(event) = app.state.poll_external_save() {
                assert!(app.state.shell.project_save.is_none());
                assert!(!app.state.platform.project_lifecycle.operation_in_progress());
                return event;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn blocked_save_keeps_new_name_and_autosave_and_refuses_concurrent_replacement() {
        let (mut app, folder) = setup(SOURCE);
        let (other, other_folder) = setup(SOURCE);
        let other_path = other_folder.0.join("review.rspiceproj");
        drop(other);
        let before = on_disk(&folder);
        deck_files::read_decks_away_here();
        rename(&mut app, "First revision");
        let blocked = deck_files::hold_next_file_task();
        start(&mut app);
        assert!(!app.state.request_close_project());
        assert!(!app.state.load_project_from_path(&other_path));
        assert!(matches!(
            app.state.save_project_scope(SaveScope::AllDocuments),
            SaveRequestOutcome::Failed(_)
        ));
        app.execute_command_key(ShellCommand::Exit.key());
        frame(&themed_context(), &mut app, DESKTOP);
        assert!(!app.state.shell.exit_requested && !app.state.shell.exit_answered);
        assert_eq!(on_disk(&folder), before);
        rename(&mut app, "Second revision");
        let autosave =
            project_checkpoint::create(&mut app.state, ProjectCheckpointReason::Autosave).unwrap();
        drop(blocked);
        assert!(matches!(
            land(&mut app),
            SaveContinuationEvent::SavedWithNewerChanges(_)
        ));
        assert_eq!(on_disk(&folder), "First revision");
        assert_eq!(
            app.state.model.workspace.content.project.name(),
            "Second revision"
        );
        assert!(project_lifecycle::has_unsaved_changes_fresh(&app.state));
        let catalog = project_checkpoint::list(&app.state.model).unwrap();
        assert!(catalog.checkpoints.contains(&autosave));
        assert!(
            catalog
                .checkpoints
                .iter()
                .any(|check| check.reason() == ProjectCheckpointReason::Save)
        );
        start(&mut app);
        assert!(land(&mut app).authorizes_destructive_action());
        assert_eq!(on_disk(&folder), "Second revision");
        assert!(!project_lifecycle::has_unsaved_changes_fresh(&app.state));
    }

    #[test]
    fn cancelled_job_and_changed_project_leave_the_disk_and_edits_alone() {
        let (mut app, folder) = setup(SOURCE);
        deck_files::read_decks_away_here();
        let path = folder.0.join("review.rspiceproj");
        let old = fs::read(&path).unwrap();
        rename(&mut app, "Unsaved rename");
        let blocked = deck_files::hold_next_file_task();
        start(&mut app);
        app.state.cancel_results_save();
        drop(blocked);
        assert!(matches!(
            land(&mut app),
            SaveContinuationEvent::Cancelled(_)
        ));
        assert_eq!(fs::read(&path).unwrap(), old);
        assert!(project_lifecycle::has_unsaved_changes_fresh(&app.state));
        // Even checking for a moved network file must wait for its worker.
        let moved = folder.0.join("moved.rspiceproj");
        fs::rename(&path, &moved).unwrap();
        let blocked = deck_files::hold_next_file_task();
        start(&mut app);
        drop(blocked);
        assert!(matches!(land(&mut app), SaveContinuationEvent::Failed(..)));
        assert!(!path.exists());
        assert!(project_lifecycle::has_unsaved_changes_fresh(&app.state));
        fs::rename(&moved, &path).unwrap();
        let blocked = deck_files::hold_next_file_task();
        start(&mut app);
        let mut external: serde_json::Value = serde_json::from_slice(&old).unwrap();
        external["workspace"]["project"]["name"] = "Renamed elsewhere".into();
        let external = serde_json::to_vec(&external).unwrap();
        fs::write(&path, &external).unwrap();
        drop(blocked);
        assert!(matches!(land(&mut app), SaveContinuationEvent::Failed(..)));
        assert_eq!(fs::read(&path).unwrap(), external);
        assert!(project_lifecycle::has_unsaved_changes_fresh(&app.state));
        assert_eq!(
            app.state.model.workspace.content.project.name(),
            "Unsaved rename"
        );
    }

    #[test]
    fn checkpoint_failure_after_publication_still_updates_the_disk_baseline() {
        let (mut app, folder) = setup(SOURCE);
        deck_files::read_decks_away_here();
        let recovery = folder.0.join("review.rspice-recovery");
        if recovery.is_dir() {
            fs::rename(&recovery, folder.0.join("unused-directory")).unwrap();
        }
        fs::write(&recovery, "blocks checkpoint directory").unwrap();
        rename(&mut app, "Written once");
        start(&mut app);
        assert!(land(&mut app).authorizes_destructive_action());
        assert_eq!(on_disk(&folder), "Written once");
        fs::remove_file(&recovery).unwrap();
        rename(&mut app, "Written twice");
        start(&mut app);
        assert!(land(&mut app).authorizes_destructive_action());
        assert_eq!(on_disk(&folder), "Written twice");
        assert!(!project_lifecycle::has_unsaved_changes_fresh(&app.state));
    }

    #[test]
    fn a_late_publication_cannot_adopt_a_baseline_in_another_session() {
        let (mut previous, folder) = setup(SOURCE);
        let (mut next, next_folder) = setup(SOURCE);
        deck_files::read_decks_away_here();
        let name = on_disk(&next_folder);
        let path = folder.0.join("review.rspiceproj");
        let before = fs::read(&path).unwrap();
        rename(&mut previous, "Old editor");
        start(&mut previous);
        // Sampling the destination while ReplaceFileW swaps the project
        // can see a missing path. Wait for this save to finish publishing,
        // leaving its completion queued for the replacement session.
        let pending = previous.state.shell.project_save.as_ref().unwrap();
        assert!(
            pending
                .publication
                .recv_timeout(Duration::from_secs(60))
                .expect("the project worker finishes"),
            "the previous editor published the project"
        );
        assert_ne!(fs::read(&path).unwrap(), before);
        assert_eq!(on_disk(&folder), "Old editor");
        // Simulate a callback arriving after a session replacement.
        next.state.shell.project_save = previous.state.shell.project_save.take();
        assert!(matches!(
            land(&mut next),
            SaveContinuationEvent::Cancelled(_)
        ));
        assert_eq!(next.state.model.workspace.content.project.name(), name);
        assert_eq!(on_disk(&next_folder), name);
        assert_eq!(on_disk(&folder), "Old editor");
        rename(&mut next, "Current editor");
        start(&mut next);
        assert!(land(&mut next).authorizes_destructive_action());
        assert_eq!(on_disk(&next_folder), "Current editor");
        assert_eq!(on_disk(&folder), "Old editor");
    }

    #[test]
    fn a_close_waits_for_the_project_after_external_files_and_reviews_a_newer_edit() {
        let (mut app, folder) = setup(SOURCE);
        edit(&mut app, EDIT);
        rename(&mut app, "Closing revision");
        deck_files::read_decks_away_here();
        app.execute_command_key(ProjectCommand::CloseProject.key());
        app.answer_confirmation(ConfirmationResponse::Yes);
        assert!(app.state.code.file_save.is_some());
        let blocked = deck_files::hold_next_file_task();
        let deadline = Instant::now() + Duration::from_secs(60);
        while app.state.code.file_save.is_some() {
            assert!(Instant::now() < deadline);
            assert!(app.state.poll_external_save().is_none());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(app.state.shell.project_save.is_some());
        assert_eq!(
            fs::read_to_string(folder.0.join("A/main.cir")).unwrap(),
            EDIT
        );
        rename(&mut app, "Keep open");
        drop(blocked);
        until_ready(&mut app, |app| app.state.shell.project_save.is_none());
        assert!(app.state.platform.project_lifecycle.is_open());
        assert!(app.state.workbench.confirmation_dialog.visible);
        assert_eq!(on_disk(&folder), "Closing revision");
        assert_eq!(
            app.state.model.workspace.content.project.name(),
            "Keep open"
        );
        app.answer_confirmation(ConfirmationResponse::Yes);
        until_ready(&mut app, |app| {
            !app.state.platform.project_lifecycle.is_open()
        });
        assert_eq!(on_disk(&folder), "Keep open");
    }
}

/// Save All writing the edited deck's file when another deck's tab,
/// one holding no edits, closes takes in what it wrote: the edited file
/// holds no edits, is not still being saved, and the save does not fail.
#[test]
fn native_save_all_lands_for_the_decks_still_open_when_another_closes() {
    let (mut app, folder) = setup(SOURCE);
    let other = folder.write("B/other.cir", SOURCE);
    assert!(app.state.open_deck_at(&other, false));
    let ids: Vec<_> = app
        .state
        .code
        .netlist
        .decks
        .iter()
        .map(|deck| deck.id)
        .collect();
    let [edited, clean] = ids[..] else {
        panic!("two decks are open: {ids:?}");
    };
    let state = &mut app.state;
    assert!(deck_files::show_deck(
        &mut state.model,
        &mut state.code.netlist,
        edited
    ));
    edit(&mut app, EDIT);
    deck_files::read_decks_away_here();
    let blocked = deck_files::hold_next_file_task();
    app.execute_command_key(ProjectCommand::Save.key());
    assert!(app.state.code.file_save.is_some());
    assert!(root(&app).pending_save.is_some());

    let state = &mut app.state;
    deck_files::close_deck_tab(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        clean,
    );
    drop(blocked);
    until_ready(&mut app, |app| {
        app.state.code.file_save.is_none() && app.state.shell.project_save.is_none()
    });

    assert_eq!(
        fs::read_to_string(folder.0.join("A/main.cir")).unwrap(),
        EDIT
    );
    let file = root(&app);
    assert!(
        file.pending_save.is_none() && !file.dirty,
        "the saved file is taken in"
    );
    let notices = super::super::notices_said(&mut app);
    assert!(
        !notices
            .iter()
            .any(|(title, _)| title.ends_with("not saved")),
        "the save does not fail: {notices:?}"
    );
}
