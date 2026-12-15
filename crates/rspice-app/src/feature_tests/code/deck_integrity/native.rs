//! File saves through the native task queue and the real frame pump.

use super::*;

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
    eprintln!(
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
    assert!(!path.with_file_name(".main.cir.saving").exists());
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
    assert!(!path.with_file_name(".main.cir.saving").exists());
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
    eprintln!("Run dispatch while storage blocked {:?}", start.elapsed());
    frame(&themed_context(), &mut app, DESKTOP);
    assert!(app.state.runs.preparing_deck.is_some());
    assert_eq!(fs::read_to_string(&nested).unwrap(), MODEL);
    drop(blocked);
    until_ready(&mut app, |app| app.state.runs.preparing_deck.is_none());
    assert_eq!(fs::read_to_string(nested).unwrap(), CHANGED);
    assert!(!app.state.external_work());
    assert!(
        app.state.runs.manual_run.pending_run_buffer.is_some()
            || app.state.runs.manual_run.last_run_buffer.is_some()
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
                app.state.code.netlist.open_deck.as_ref(),
                period,
                time,
                &ctx,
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
    eprintln!("Draft dispatch while storage blocked {:?}", start.elapsed());
    assert_eq!(drafts(), 0);
    drop(blocked);
    let deadline = Instant::now() + period;
    while drafts() == 0 {
        assert!(Instant::now() < deadline);
        tick(&mut app, now + period);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(drafts(), 1);
    app.state.code.deck_drafts = Box::default();
    // Remove only editor state to model a subsequent launch.
    let clean = deck_files::read_file(&original, app.state.workbench.messages()).unwrap();
    let deck = app.state.code.netlist.open_deck.as_mut().unwrap();
    deck.root = clean;
    deck.includes.clear();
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
    let deck = app.state.code.netlist.open_deck.as_ref().unwrap();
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
            let deck = app.state.code.netlist.open_deck.as_ref();
            app.state
                .code
                .deck_drafts
                .tick(deck, Duration::from_secs(1), now, &ctx)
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
                )
                .unwrap();
            let draft = start.elapsed();
            let start = Instant::now();
            app.execute_command_key(ProjectCommand::SaveAll.key());
            let save = start.elapsed();
            while app.state.code.file_save.is_some() {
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
        eprintln!(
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
    while app.state.code.file_save.is_some() {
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
                    deck_files::show_deck(&mut run.state.model, &mut run.state.code.netlist);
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
        eprintln!(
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
                project_lifecycle::nothing_to_save(&app.state, scope),
                embedded.is_none()
            );
            let start = Instant::now();
            let _ = app.state.save_project_scope(scope);
            let dispatch = start.elapsed();
            let mut peak = Duration::ZERO;
            while app.state.code.file_save.is_some() {
                assert!(start.elapsed() < Duration::from_secs(120));
                std::thread::sleep(Duration::from_millis(1));
                let poll = Instant::now();
                let _ = app.state.poll_external_save();
                peak = peak.max(poll.elapsed());
            }
            let elapsed = start.elapsed();
            let bytes = fs::read(&project).unwrap();
            eprintln!(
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
            assert!(project_lifecycle::nothing_to_save(&app.state, scope));
            assert!(!app.state.external_work());
            assert_eq!(
                fs::read(folder.0.join("A/main.cir")).unwrap(),
                expected.as_bytes()
            );
        }
    }
}
