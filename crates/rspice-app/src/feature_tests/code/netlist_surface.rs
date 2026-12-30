//! The Netlist surface drawn through the whole application: a problem
//! step that goes to its finding, and the run strip at every phase.

use crate::workbench::{RSpiceApp, features};
use egui::vec2;
use rspice_app_code::workbench::surfaces::netlist::fixtures::{keep_deck_run, seal_manual_run};
use rspice_app_code::workbench::surfaces::netlist::{
    RunStripPhase, reveal_in_netlist, run_strip_projection, show_prepared, step_netlist_problem,
};
use rspice_ui_kit::raster::HeadlessContext as _;

/// F8 in the netlist editor goes to the deck's next finding, on its
/// column, and Shift+F8 back; each says which finding it reached. A
/// finding of the deck's own file counts though it names that file.
#[test]
fn a_problem_step_in_the_deck_goes_to_the_finding_and_says_which() {
    use rspice_app_code::workbench::documents::netlist_document;
    use rspice_app_code::workbench::documents::source_editing::{ProblemStep, queue_problem_step};
    use rspice_app_state::state::netlist_diagnostics::{Diagnostic, NetlistDiagnosticCollection};
    use rspice_vocabulary::diagnostics::DiagnosticSeverity;

    let deck = "deck\nR1 1 0 1k\nC1 1 0 1pp\n.end\n";
    let mut app = RSpiceApp::test_instance();
    app.state.seed_test_deck(deck.to_owned());
    let mut root = Diagnostic::current("lint", "UNITS", DiagnosticSeverity::Warning, "1pp");
    root.source_path = Some(std::path::PathBuf::from("deck.cir"));
    root.column = Some(7);
    let root = root.with_line(Some(2));
    let first =
        Diagnostic::current("lint", "NODE", DiagnosticSeverity::Error, "node 1").with_line(Some(1));
    app.state.code.netlist.diagnostics = std::sync::Arc::new(
        NetlistDiagnosticCollection::try_new(vec![root, first], deck)
            .expect("the fixture collection is well formed"),
    );
    // These findings stand for the deck's validation: it is not re-run.
    let revision = app.state.code.netlist.revision;
    app.state.code.netlist.mark_validated_for_test(revision);

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(900.0, 600.0),
        )),
        ..Default::default()
    };
    let editor = netlist_document::editor_id_in(&app.state.model, &app.state.code.netlist);
    // The page's order: the step, the reveal it queued, then the editor.
    let press = |app: &mut RSpiceApp, step: ProblemStep| {
        for frame in 0..3 {
            let _ = ctx.clone().run_headless(input.clone(), |ui| {
                if frame == 0 {
                    ui.ctx().memory_mut(|memory| memory.request_focus(editor));
                    queue_problem_step(ui.ctx(), editor, step);
                }
                step_netlist_problem(
                    ui.ctx(),
                    &app.state.model,
                    &app.state.code.netlist,
                    &mut app.state.workbench,
                    editor,
                );
                reveal_in_netlist(ui, &app.state.model, &mut app.state.code.netlist, editor);
                let state = &mut app.state;
                netlist_document::show_editor(
                    ui,
                    &mut state.model,
                    &mut state.code.netlist,
                    &state.code.source_editing.include_resolutions,
                    &state.runs,
                    &mut state.workbench,
                );
            });
        }
        let caret = app.state.code.netlist.cursor_char_index;
        let before = deck.chars().take(caret).collect::<String>();
        let line = before.matches('\n').count() + 1;
        let column = before.chars().rev().take_while(|c| *c != '\n').count() + 1;
        (
            (line, column),
            app.state.prompt_text().unwrap_or_default().to_owned(),
        )
    };

    assert_eq!(
        press(&mut app, ProblemStep::Next),
        ((2, 1), "Error 1 of 2, line 2: node 1".to_owned())
    );
    assert_eq!(
        press(&mut app, ProblemStep::Next),
        ((3, 8), "Warning 2 of 2, line 3: 1pp".to_owned()),
        "on the finding's column"
    );
    assert_eq!(press(&mut app, ProblemStep::Previous).0, (2, 1));
    assert_eq!(press(&mut app, ProblemStep::Previous).0, (3, 8), "wraps");
}

/// Render the deck stage and read back the strip's own 24-point band.
///
/// The band is where the strip is or is not: a phase that painted nothing
/// there, or two phases that painted the same thing, would be a strip that
/// states its status in prose only.
fn run_strip_band(
    width: f32,
    phase: RunStripPhase,
) -> (rspice_app_workbench::ui::raster::Canvas, Vec<u8>) {
    const DECK: &str = "run strip fixture\nV1 out 0 1\nR1 out 0 1k\n.op\n.end\n";
    const EDITED: &str = "run strip fixture\nV1 out 0 1\nR1 out 0 2k\n.op\n.end\n";

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = rspice_app_state::workbench::workspace::Workspace::Netlist;
    app.state.seed_test_deck(DECK.to_owned());
    keep_deck_run(&app.state.code.netlist, &mut app.state.runs, 7, DECK);
    seal_manual_run(&mut app.state.model, 7, 0xAB, 4);
    match phase {
        RunStripPhase::Current => {}
        RunStripPhase::Snapshot => {
            assert!(
                rspice_app_code::workbench::documents::netlist_document::show_manual_run_input_in(
                    &mut app.state.model,
                    &mut app.state.code.netlist,
                    &app.state.runs,
                    7
                )
            );
        }
        RunStripPhase::Edited => {
            assert!(
                rspice_app_code::workbench::documents::netlist_document::edit_deck_file(
                    &mut app.state.model,
                    &mut app.state.code.netlist,
                    EDITED.to_owned()
                )
            );
        }
        RunStripPhase::Running => {
            seal_manual_run(&mut app.state.model, 8, 0xCD, 5);
            app.state.runs.manual_run.pending =
                Some(rspice_app_runs::simulation::manual_run::PendingDeckRun {
                    deck: app.state.code.netlist.decks.first().expect("a deck").id,
                    run: 8,
                    text: DECK.into(),
                    includes: Default::default(),
                });
        }
    }
    assert_eq!(
        run_strip_projection(&app.state.model, &app.state.code.netlist, &app.state.runs)
            .map(|projection| projection.phase),
        Some(phase),
        "the raster fixture must actually be in the phase it renders"
    );

    let canvas = rspice_app_workbench::ui::raster::render(vec2(width, 520.0), |ui, background| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(background))
            .show(ui, |ui| {
                show_prepared(ui, &mut features::cx_with_menu_answers(&mut app, |_| false));
            });
    });
    // The run's band is at least an advisory row high and stands first on
    // the page: these are its points.
    const BAND_PROBE: f32 = 24.0;
    let band = egui::Rect::from_min_max(egui::pos2(0.0, 1.0), egui::pos2(width, BAND_PROBE - 1.0));
    let pixels = canvas
        .pixels_in(band)
        .flat_map(|pixel| pixel.to_array())
        .collect::<Vec<_>>();
    assert!(!pixels.is_empty(), "the strip band is off canvas");
    assert!(
        pixels
            .chunks_exact(4)
            .any(|pixel| pixel != canvas.background().to_array()),
        "the strip band painted nothing"
    );
    (canvas, pixels)
}

#[test]
fn run_strip_paints_a_distinct_row_for_every_phase_at_both_stage_widths() {
    for width in [1600.0, 1000.0] {
        let (_, current) = run_strip_band(width, RunStripPhase::Current);
        let (_, edited) = run_strip_band(width, RunStripPhase::Edited);
        let (_, running) = run_strip_band(width, RunStripPhase::Running);
        assert_ne!(current, edited, "ok and warn must not render alike");
        assert_ne!(current, running, "ok and running must not render alike");
        assert_ne!(edited, running, "warn and running must not render alike");
    }
}

/// A finding opened from Problems stands the caret on its line and column
/// with the keyboard in the text, and so does the click that goes back to
/// another file's tab.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_finding_or_a_tab_opened_by_a_click_has_the_keyboard_in_its_text() {
    use super::netlist_workflow::{Folder, app_with_deck};
    use crate::feature_tests::replay::Replay;
    use egui::accesskit::Role;
    use rspice_app_code::workbench::documents::deck_files;
    use rspice_app_code::workbench::documents::netlist_document::{
        editor_id_in, open_diagnostic_location,
    };
    use rspice_app_state::workbench::workspace::Workspace;

    let folder = Folder::new();
    folder.write("load.inc", "R2 out 0 1k\n");
    let deck = "* µA diode\n.include load.inc\nD1 in out nosuch\nV1 in 0 1\n.op\n.end\n";
    let path = folder.write("diode.cir", deck);
    let mut app = app_with_deck(&path);
    app.state.workbench.activate(Workspace::Netlist);
    let mut replay = Replay::of(app);
    replay.frames(Vec::new());
    let has_keyboard = |replay: &Replay| {
        let state = &replay.app.state;
        replay.ctx().memory(|memory| memory.focused())
            == Some(editor_id_in(&state.model, &state.code.netlist))
    };
    let finding = replay
        .app
        .state
        .code
        .netlist
        .diagnostics
        .iter()
        .find(|finding| finding.message.contains("nosuch"))
        .expect("the unknown model is found")
        .canonical
        .diagnostic_id;

    let state = &mut replay.app.state;
    let id = state.code.netlist.decks.first().expect("the deck").id;
    let messages = state.workbench.messages();
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        id,
        &folder.0.join("load.inc"),
        messages,
    )
    .expect("the include opens");
    replay.frames(Vec::new());
    assert!(!has_keyboard(&replay), "nothing has asked for the keyboard");

    let state = &mut replay.app.state;
    open_diagnostic_location(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.workbench,
        finding,
    )
    .expect("the finding opens");
    replay.frames(Vec::new());
    assert!(has_keyboard(&replay), "in the deck the finding is of");
    let before = &deck[..deck.find("nosuch").expect("the model's name")];
    assert_eq!(
        replay.app.state.code.netlist.cursor_char_index,
        before.chars().count()
    );

    replay.click("load.inc", Role::Tab);
    assert!(replay.app.state.code.netlist.front.include().is_some());
    assert!(has_keyboard(&replay), "in the include, by its tab");
}

/// A file the deck includes, changed since the run read it, is named beside
/// the run, and the comparison of the deck with the run's input shows what
/// changed in it.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_file_changed_since_the_run_is_named_beside_it_and_compared() {
    use super::netlist_workflow::{Folder, app_with_deck};
    use crate::feature_tests::replay::Replay;
    use rspice_app_code::workbench::documents::deck_files;
    use rspice_app_code::workbench::documents::netlist_document::{
        CompareSide, compare, edit_deck_file,
    };
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::workbench::framework::command_registry::ids;

    let folder = Folder::new();
    folder.write("load.inc", "R2 out 0 1k\n");
    let path = folder.write(
        "divider.cir",
        "* divider\n.include load.inc\nV1 in 0 1\nR1 in out 1k\n.op\n.end\n",
    );
    let mut app = app_with_deck(&path);
    app.state.workbench.activate(Workspace::Netlist);
    let mut replay = Replay::of(app);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let frames_until = |replay: &mut Replay, done: &dyn Fn(&RSpiceApp) -> bool| {
        while !done(&replay.app) {
            assert!(std::time::Instant::now() < deadline, "it never happened");
            replay.frames(Vec::new());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let phase = |app: &RSpiceApp| {
        run_strip_projection(&app.state.model, &app.state.code.netlist, &app.state.runs)
            .map(|projection| projection.phase)
    };
    replay.frames(Vec::new());
    replay.app.execute_command_key(ids::RUN_SIMULATION);
    frames_until(&mut replay, &|app| {
        let runs = &app.state.model.simulation.retained.runs;
        runs.iter().any(|run| run.lifecycle.is_terminal())
            && phase(app) == Some(RunStripPhase::Current)
    });

    let state = &mut replay.app.state;
    let deck = state.code.netlist.decks.first().expect("the deck").id;
    let messages = state.workbench.messages();
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        deck,
        &folder.0.join("load.inc"),
        messages,
    )
    .expect("the include opens");
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        "R2 out 0 2k\n".to_owned()
    ));
    assert!(deck_files::show_deck(
        &mut state.model,
        &mut state.code.netlist,
        deck
    ));
    frames_until(&mut replay, &|app| {
        phase(app) == Some(RunStripPhase::Edited)
    });
    let shown = super::netlist_document::painted_text(&replay.frame(Vec::new()));
    assert!(
        shown
            .lines()
            .any(|text| text.ends_with("load.inc changed since")),
        "{shown}"
    );

    let state = &mut replay.app.state;
    let run = state.model.simulation.retained.runs[0].id;
    compare(
        &mut state.model,
        &mut state.code.netlist,
        &state.runs,
        CompareSide::RunInput(run),
        CompareSide::Deck(deck),
        messages,
    )
    .expect("both sides have a text");
    let told = state.model.simulation.source.netlist_content.as_str();
    assert!(told.contains("-R2 out 0 1k\n+R2 out 0 2k\n"), "{told}");
    assert!(
        told.contains("--- load.inc as Run 1 read it\n+++ load.inc\n"),
        "{told}"
    );
}
