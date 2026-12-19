//! The Netlist workspace's tabs, in whole applications: the generated
//! netlist first, every tab closing, what Run runs as tabs come to the front
//! and close, and the tab a run's input opens on.

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{DESKTOP, themed_context};
use crate::workbench::examples::hierarchy_reference;
use rspice_app_code::workbench::documents::netlist_document::{self, CompareSide, NetlistTab};
use rspice_app_state::state::SimulationRunIntent;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::chrome::document_bar::{
    WorkspaceDocumentDescriptor, activate_document, close_document, document_descriptors,
    visible_documents,
};
use rspice_app_workbench::workbench::framework::command_registry::ids;

const DECK: &str = "standalone\nV1 out 0 1\nR1 out 0 1k\n.op\n.end\n";

/// The hierarchical reference design on the Netlist workspace, with its
/// generated netlist built and the engineer's deck.cir open in front.
fn plan_and_deck_session() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state = hierarchy_reference::build().state;
    app.state.seed_test_deck(DECK);
    app.state.workbench.activate(Workspace::Netlist);
    application_frame(&mut app);
    app
}

/// One whole application frame on a desktop window.
fn application_frame(app: &mut RSpiceApp) {
    application_frame_at(app, 0.0);
}

/// One whole application frame on a desktop window, `seconds` into the
/// session.
fn application_frame_at(app: &mut RSpiceApp, seconds: f64) {
    let _ = drawn_frame_at(app, seconds);
}

/// One whole application frame `seconds` into the session, and every string
/// it painted, one per line.
fn drawn_frame_at(app: &mut RSpiceApp, seconds: f64) -> String {
    drawn_frame_sized(app, seconds, DESKTOP)
}

/// One whole application frame `seconds` into the session on a window of
/// `size`, and every string it painted, one per line.
fn drawn_frame_sized(app: &mut RSpiceApp, seconds: f64, size: egui::Vec2) -> String {
    fn collect(shape: &egui::epaint::Shape, text: &mut String) {
        match shape {
            egui::epaint::Shape::Text(shape) => {
                text.push_str(shape.galley.text());
                text.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, text);
                }
            }
            _ => {}
        }
    }
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        time: Some(seconds),
        ..Default::default()
    };
    let output = themed_context().run_ui(input, |ui| {
        app.prepare_frame(ui.ctx());
        app.render_frame_chrome(ui);
        app.render_frame_dialogs(ui.ctx());
    });
    let mut text = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut text);
    }
    text
}

/// The tab strip's tabs, by label and whether each closes.
fn tabs(app: &RSpiceApp) -> Vec<(String, bool)> {
    document_descriptors(&app.state)
        .into_iter()
        .map(|tab| (tab.label, tab.closable))
        .collect()
}

fn tab_labelled(app: &RSpiceApp, label: &str) -> WorkspaceDocumentDescriptor {
    document_descriptors(&app.state)
        .into_iter()
        .find(|tab| tab.label == label)
        .unwrap_or_else(|| panic!("no tab is labelled {label}: {:?}", tabs(app)))
}

/// The page's tabs as the strip lists them.
fn netlist_documents(
    app: &RSpiceApp,
) -> Vec<rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocument> {
    rspice_app_code::workbench::chrome::document_bar::code::netlist_workspace_documents(
        app.state
            .code
            .netlist_tabs(&app.state.model, app.state.workbench.messages()),
    )
}

/// Press F5 and say what it ran: the deck as written, or the plan.
fn press_run(app: &mut RSpiceApp) -> &'static str {
    app.execute_command_key(ids::RUN_SIMULATION);
    let execution = &app.state.model.simulation.execution;
    let deck =
        execution.trigger_simulation && execution.run_intent == SimulationRunIntent::ManualDeck;
    let plan = app.state.runs.preflight.take_run_and_queue_request();
    match (deck, plan) {
        (true, false) => "deck",
        (false, true) => "plan",
        (false, false) => "nothing",
        (true, true) => "both",
    }
}

/// The toolbar verbs `drawn` painted, of every verb a Netlist tab has had,
/// a verb with a shortcut painted with it in brackets.
fn toolbar_verbs(drawn: &str) -> Vec<&'static str> {
    [
        "Save",
        "Save deck",
        "Save deck as",
        "Save include",
        "New deck from netlist",
        "Export deck",
        "Export deck copy",
        "Export netlist",
        "Export generated deck",
        "Compare",
        "Compare with earlier build",
        "Compare generated revisions",
    ]
    .into_iter()
    .filter(|verb| {
        drawn.lines().any(|line| {
            line.strip_prefix(*verb)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(" ("))
        })
    })
    .collect()
}

/// The strip draws the generated netlist first even when the deck was open
/// before the generated netlist was built.
#[test]
fn the_generated_tab_leads_the_strip_when_the_deck_opened_first() {
    let mut app = RSpiceApp::test_instance();
    app.state = hierarchy_reference::build().state;
    app.state.seed_test_deck(DECK);
    app.state.workbench.activate(Workspace::Netlist);
    application_frame(&mut app);
    application_frame(&mut app);

    let strip = visible_documents(&app.state)
        .into_iter()
        .map(|tab| tab.label())
        .collect::<Vec<_>>();
    assert_eq!(strip, ["Generated netlist", "deck.cir"]);
}

/// On a 1024-point window the toolbar still says what Run runs: the deck's
/// chip stays beside Run.
#[test]
fn the_deck_chip_stays_beside_run_on_a_small_window() {
    let mut app = plan_and_deck_session();
    let drawn = drawn_frame_sized(&mut app, 1.0, egui::vec2(1024.0, 768.0));
    assert!(drawn.lines().any(|line| line == "Deck"), "{drawn}");
}

/// Each tab's toolbar holds only the verbs that tab has: the deck is saved,
/// saved elsewhere, exported and compared, with one Save; the generated
/// netlist is saved as a deck, exported and compared with an earlier build.
#[test]
fn the_toolbar_offers_each_tab_only_its_own_verbs() {
    let mut app = plan_and_deck_session();
    let drawn = drawn_frame_at(&mut app, 1.0);
    assert_eq!(
        toolbar_verbs(&drawn),
        ["Save deck", "Save deck as", "Export deck", "Compare"],
        "the deck"
    );
    // A verb's button says only the verb; its key is on its hover.
    assert!(drawn.lines().any(|line| line == "Save deck"), "{drawn}");

    let generated = tab_labelled(&app, "Generated netlist").id;
    assert!(activate_document(&mut app.state, &generated));
    assert_eq!(
        toolbar_verbs(&drawn_frame_at(&mut app, 2.0)),
        [
            "New deck from netlist",
            "Export netlist",
            "Compare with earlier build"
        ],
        "the generated netlist"
    );
}

/// The deck's Compare menu compares it with its file on disk, the last
/// run's input or the generated netlist; with no run yet, the run's row is
/// there and cannot be taken. Comparing with the file opens the view of
/// the edit on a tab naming both.
#[test]
fn the_decks_compare_menu_opens_the_comparison_chosen() {
    use crate::feature_tests::replay::Replay;
    use egui::accesskit::Role;

    let folder =
        std::env::temp_dir().join(format!("rspice-deck-compare-menu-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("fixture folder");
    let mut replay = Replay::new();
    assert!(replay.app.state.open_test_deck(
        DECK.to_owned(),
        Some(folder.join("amp_tb.cir")),
        "amp_tb.cir"
    ));
    replay.app.state.workbench.workspace = Workspace::Netlist;
    assert!(netlist_document::edit_deck_file(
        &mut replay.app.state.model,
        &mut replay.app.state.code.netlist,
        DECK.replace("1k", "2k"),
    ));

    let menu = replay.click("Compare", Role::Button);
    let rows = menu
        .iter()
        .filter(|control| control.role == Role::Button)
        .map(|control| control.label.as_str())
        .collect::<Vec<_>>();
    for offered in [
        "With its file on disk",
        "With the last run's input",
        "With the generated netlist",
    ] {
        assert!(rows.contains(&offered), "{offered}: {rows:?}");
    }

    replay.click("With its file on disk", Role::Button);
    let view = tab_labelled(&replay.app, "amp_tb.cir on disk vs amp_tb.cir");
    assert!(view.active, "{view:?}");
    assert!(
        replay
            .app
            .state
            .model
            .simulation
            .source
            .netlist_content
            .contains("\n-R1 out 0 1k\n+R1 out 0 2k\n"),
        "the view shows the edit"
    );
    std::fs::remove_dir_all(folder).expect("fixture removed");
}

/// The generated netlist comes first, and closes as the deck beside it
/// does.
#[test]
fn the_generated_netlist_comes_first_and_closes() {
    let app = plan_and_deck_session();

    assert_eq!(
        tabs(&app),
        [
            ("Generated netlist".to_owned(), true),
            ("deck.cir".to_owned(), true),
        ]
    );
}

/// Every tab of the page closes, the generated netlist's too: with none
/// open the page says where a netlist opens from, and Show in netlist
/// opens the generated netlist's tab again.
#[test]
fn every_tab_closes_and_show_in_netlist_opens_the_generated_netlist_again() {
    let mut app = plan_and_deck_session();
    for label in ["Generated netlist", "deck.cir"] {
        let tab = tab_labelled(&app, label).id;
        let documents = netlist_documents(&app);
        assert!(close_document(&mut app.state, &tab, &documents), "{label}");
        application_frame(&mut app);
    }
    assert_eq!(tabs(&app), Vec::<(String, bool)>::new());
    assert!(app.state.code.netlist.shows_nothing());
    let drawn = drawn_frame_at(&mut app, 1.0);
    assert!(
        drawn
            .lines()
            .any(|line| line == "Open a netlist from the list."),
        "{drawn}"
    );

    let state = &mut app.state;
    netlist_document::show_generated_deck(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.workbench,
    );
    application_frame(&mut app);
    assert_eq!(tabs(&app), [("Generated netlist".to_owned(), true)]);
    assert!(tab_labelled(&app, "Generated netlist").active);
}

/// Ctrl+Shift+Tab and Ctrl+Tab move between the page's tabs, and Ctrl+W
/// closes the one in front.
#[test]
fn the_tab_keys_move_between_and_close_the_netlist_tabs() {
    use crate::workbench::commands::vocabulary::ShellCommand;
    let mut app = plan_and_deck_session();
    assert!(tab_labelled(&app, "deck.cir").active);

    app.execute_command_key(ShellCommand::PreviousDocument.key());
    application_frame(&mut app);
    assert!(tab_labelled(&app, "Generated netlist").active);
    app.execute_command_key(ShellCommand::NextDocument.key());
    application_frame(&mut app);
    assert!(tab_labelled(&app, "deck.cir").active);

    app.execute_command_key(ShellCommand::CloseActiveDocument.key());
    application_frame(&mut app);
    assert_eq!(tabs(&app), [("Generated netlist".to_owned(), true)]);
    assert!(tab_labelled(&app, "Generated netlist").active);
}

/// The Generated netlist keeps its tab while another is in front: a design
/// with parts whose netlist cannot be built has its Generated tab beside the
/// deck's, and pressing the deck's tab leaves it in the strip as the way
/// back to why it cannot be built.
#[test]
fn the_generated_tab_stays_when_another_tab_is_in_front() {
    let mut app = RSpiceApp::test_instance();
    app.state = hierarchy_reference::build().state;
    // A part placing a cell the project does not hold: the test's design
    // has parts, and its netlist cannot be built.
    let mut absent =
        rspice_app_state::state::LibraryCellInstance::new("work", "absent", "schematic");
    absent.terminal_order = vec!["a".to_owned(), "b".to_owned()];
    app.state
        .model
        .schematic
        .add_library_cell_component(rspice_app_state::state::Point::new(900, 900), absent);
    app.state.sync_active_schematic_to_workspace();
    app.state.seed_test_deck(DECK);
    app.state.workbench.activate(Workspace::Netlist);
    application_frame(&mut app);
    let generated = tab_labelled(&app, "Generated netlist").id;
    assert!(activate_document(&mut app.state, &generated));
    application_frame(&mut app);
    assert!(
        matches!(
            app.state.model.netlist_artifacts.generation_refusal,
            Some(rspice_app_state::state::GenerationRefusal::Refused { .. })
        ),
        "the netlist cannot be built"
    );
    assert!(
        app.state
            .model
            .netlist_artifacts
            .generated_document
            .is_none()
    );

    let deck = tab_labelled(&app, "deck.cir").id;
    assert!(activate_document(&mut app.state, &deck));
    application_frame(&mut app);

    assert_eq!(
        tabs(&app),
        [
            ("Generated netlist".to_owned(), true),
            ("deck.cir".to_owned(), true),
        ],
        "the Generated tab stays beside the deck in front"
    );
    assert!(tab_labelled(&app, "deck.cir").active);
    assert_eq!(
        tab_labelled(&app, "Generated netlist").id,
        generated,
        "one id, built or not"
    );
}

/// The generated netlist runs with the plan: its tab in front makes the
/// plan what F5 runs, where the deck in front ran the deck.
#[test]
fn the_generated_netlist_in_front_makes_the_plan_what_runs() {
    let mut app = plan_and_deck_session();
    let generated = tab_labelled(&app, "Generated netlist").id;

    assert!(activate_document(&mut app.state, &generated));

    assert_eq!(app.state.code.netlist.front, NetlistTab::Generated);
    assert_eq!(press_run(&mut app), "plan");
}

/// Closing the deck's tab while it is what runs takes the tab, brings the
/// tab beside it to the front, and F5 runs the plan.
#[test]
fn closing_the_deck_tab_that_runs_makes_the_plan_what_runs() {
    let mut app = plan_and_deck_session();
    let deck = tab_labelled(&app, "deck.cir");
    assert!(deck.active, "the deck opened in front");
    let documents =
        rspice_app_code::workbench::chrome::document_bar::code::netlist_workspace_documents(
            app.state
                .code
                .netlist_tabs(&app.state.model, app.state.workbench.messages()),
        );

    assert!(close_document(&mut app.state, &deck.id, &documents));
    application_frame(&mut app);

    assert_eq!(
        tabs(&app),
        [("Generated netlist".to_owned(), true)],
        "the deck's tab has gone and stays gone"
    );
    assert_eq!(app.state.code.netlist.front, NetlistTab::Generated);
    assert_eq!(press_run(&mut app), "plan");
}

/// A comparison or a run's input opened over an include closes back to the
/// include while its tab is open, not to the deck that reads it.
#[test]
fn closing_a_comparison_opened_over_an_include_returns_to_the_include() {
    use rspice_app_code::workbench::documents::netlist_document::fixtures::{
        DECK_INCLUDE, seed_deck_with_include,
    };
    use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Netlist);
    let state = &mut app.state;
    seed_deck_with_include(&mut state.model, &mut state.code.netlist);
    netlist_document::open_netlist_dependency_from_root_in(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        netlist_document::NetlistRoot::Deck,
        DECK_INCLUDE,
        state.workbench.messages(),
    )
    .expect("the deck's include opens");
    state.runs.manual_run.last_run_buffer = Some("ran\nR1 1 0 1k\n.op\n.end\n".into());
    state.runs.manual_run.last_run_id = Some(3);
    application_frame(&mut app);
    assert_eq!(app.state.code.netlist.front.include(), Some(DECK_INCLUDE));

    let state = &mut app.state;
    netlist_document::compare_run_deck_snapshot_in(
        &mut state.model,
        &mut state.code.netlist,
        &state.runs,
        state.workbench.messages(),
    )
    .expect("the run's input compares with the deck");
    application_frame(&mut app);
    assert!(app.state.code.netlist.front.is_comparison());
    let documents = netlist_documents(&app);
    assert!(close_document(
        &mut app.state,
        &WorkspaceDocumentId::NetlistComparison,
        &documents
    ));
    application_frame(&mut app);
    assert_eq!(
        app.state.code.netlist.front.include(),
        Some(DECK_INCLUDE),
        "the comparison closes back to the include"
    );

    let state = &mut app.state;
    assert!(netlist_document::open_run_deck_snapshot_in(
        &mut state.model,
        &mut state.code.netlist,
        &state.runs
    ));
    application_frame(&mut app);
    let documents = netlist_documents(&app);
    assert!(close_document(
        &mut app.state,
        &WorkspaceDocumentId::NetlistRunInput {
            run: 3,
            point: None
        },
        &documents
    ));
    application_frame(&mut app);
    assert_eq!(
        app.state.code.netlist.front.include(),
        Some(DECK_INCLUDE),
        "the run's input closes back to the include"
    );
}

/// A manual run's input tab keeps the text its run read: after a later run,
/// it holds the same text through the frames and when the reader leaves it
/// and comes back.
#[test]
fn a_manual_run_input_keeps_its_runs_text_after_a_later_run() {
    const FIRST: &str = "first run\nV1 1 0 1\nR1 1 0 1k\n.op\n.end\n";
    const SECOND: &str = "second run\nV1 1 0 1\nR1 1 0 2k\n.op\n.end\n";
    let mut app = plan_and_deck_session();
    app.state.runs.manual_run.last_run_buffer = Some(FIRST.into());
    app.state.runs.manual_run.last_run_id = Some(1);
    let state = &mut app.state;
    assert!(netlist_document::open_run_deck_snapshot_in(
        &mut state.model,
        &mut state.code.netlist,
        &state.runs
    ));
    application_frame(&mut app);

    app.state.runs.manual_run.last_run_buffer = Some(SECOND.into());
    app.state.runs.manual_run.last_run_id = Some(2);
    application_frame(&mut app);
    assert_eq!(app.state.model.simulation.source.netlist_content, FIRST);

    let deck = tab_labelled(&app, "deck.cir").id;
    assert!(activate_document(&mut app.state, &deck));
    application_frame(&mut app);
    let input = tab_labelled(&app, "Run 1 input").id;
    assert!(activate_document(&mut app.state, &input));
    application_frame(&mut app);
    assert_eq!(app.state.model.simulation.source.netlist_content, FIRST);
    assert!(tab_labelled(&app, "Run 1 input").active);
}

/// A run's input opened from Results is a tab named for the run, holding
/// the text the run read through the frames after, and the inspector says
/// which run it is and what that run ran.
#[test]
fn a_run_input_opened_from_results_is_a_tab_that_keeps_its_text() {
    use crate::workbench::commands::tests::{RunOrigin, app_with_prepared_run};
    use rspice_app_results::workbench::results::commands::ResultsCommand;
    use rspice_app_state::state::{ExecutedDeck, ExecutedDeckPoint};

    const INPUT: &str = "task deck\nV1 1 0 1\nR1 1 0 1k\n.op\n.end\n";
    let mut app = app_with_prepared_run(RunOrigin::ActivePlan);
    let run = app
        .state
        .model
        .simulation
        .active_run()
        .expect("the fixture selected a run")
        .id;
    app.state
        .model
        .simulation
        .retained
        .executed_decks
        .retain(ExecutedDeck {
            run_id: run,
            points: vec![ExecutedDeckPoint::new("nominal", INPUT.into(), Vec::new())],
        });

    app.execute_command_key(ResultsCommand::OpenTaskDeck.key());
    application_frame(&mut app);
    application_frame(&mut app);

    assert_eq!(app.state.workbench.workspace, Workspace::Netlist);
    let tab = tab_labelled(&app, &format!("Run {run} input"));
    assert!(tab.active, "{tab:?}");
    assert_eq!(app.state.model.simulation.source.netlist_content, INPUT);

    // The inspector states whose input it is, naming the plan that ran.
    let plan = app
        .state
        .model
        .sim_setup
        .active_plan_name()
        .as_str()
        .to_owned();
    let painted = drawn_frame_at(&mut app, 0.0);
    for row in ["Run input", "Run", &run.to_string(), "Ran", plan.as_str()] {
        assert!(
            painted.lines().any(|line| line == row),
            "the inspector shows {row}: {painted}"
        );
    }
    assert!(
        !painted.lines().any(|line| line == "The test"),
        "the plan is named, not called the plan: {painted}"
    );
}

/// The deck compared with its file on disk shows what was typed since, on
/// a tab naming both sides; closing the view brings the deck back with the
/// edit, and the deck is still what F5 runs.
#[test]
fn the_deck_compared_with_its_file_shows_the_edit_on_a_tab_naming_both() {
    let folder = std::env::temp_dir().join(format!(
        "rspice-deck-disk-comparison-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&folder).expect("fixture folder");
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.open_test_deck(
        DECK.to_owned(),
        Some(folder.join("amp_tb.cir")),
        "amp_tb.cir"
    ));
    app.state.workbench.workspace = Workspace::Netlist;
    let edited = DECK.replace("1k", "2k");
    assert!(netlist_document::edit_deck_file(
        &mut app.state.model,
        &mut app.state.code.netlist,
        edited.clone(),
    ));
    let deck = app
        .state
        .code
        .netlist
        .decks
        .first()
        .expect("the deck is open")
        .id;

    netlist_document::compare(
        &mut app.state.model,
        &mut app.state.code.netlist,
        &app.state.runs,
        CompareSide::DiskFile(deck),
        CompareSide::Deck(deck),
        app.state.workbench.messages(),
    )
    .expect("the deck and its file compare");
    application_frame(&mut app);

    let view = tab_labelled(&app, "amp_tb.cir on disk vs amp_tb.cir");
    assert!(view.active && view.closable, "{view:?}");
    let shown = app.state.model.simulation.source.netlist_content.clone();
    assert!(
        shown.starts_with("--- amp_tb.cir on disk\n+++ amp_tb.cir\n"),
        "{shown}"
    );
    assert!(shown.contains("\n-R1 out 0 1k\n+R1 out 0 2k\n"), "{shown}");
    // The view lists the lines, not the diff's own headers, and the
    // inspector names the two texts and counts what changed.
    let painted = drawn_frame_at(&mut app, 1.0);
    assert!(
        !painted.lines().any(|line| line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("@@")),
        "{painted}"
    );
    for row in [
        "R1 out 0 2k",
        "From",
        "amp_tb.cir on disk",
        "To",
        "amp_tb.cir",
        "Added",
        "Removed",
        "1 line",
    ] {
        assert!(painted.lines().any(|line| line == row), "{row}: {painted}");
    }
    assert_eq!(press_run(&mut app), "deck", "a view leaves what runs");

    let documents =
        rspice_app_code::workbench::chrome::document_bar::code::netlist_workspace_documents(
            app.state
                .code
                .netlist_tabs(&app.state.model, app.state.workbench.messages()),
        );
    assert!(close_document(&mut app.state, &view.id, &documents));
    assert_eq!(app.state.code.netlist.front, NetlistTab::Deck(deck));
    assert_eq!(app.state.model.simulation.source.netlist_content, edited);
    std::fs::remove_dir_all(folder).expect("fixture removed");
}

/// The deck compared with the generated netlist, and the generated netlist
/// with its previous build, each name their sides on the tab.
#[test]
fn a_comparison_tab_names_the_two_texts_it_compares() {
    let mut app = plan_and_deck_session();
    let deck = app
        .state
        .code
        .netlist
        .decks
        .first()
        .expect("the deck is open")
        .id;

    netlist_document::compare(
        &mut app.state.model,
        &mut app.state.code.netlist,
        &app.state.runs,
        CompareSide::Deck(deck),
        CompareSide::Generated,
        app.state.workbench.messages(),
    )
    .expect("the deck and the generated netlist compare");

    assert!(tab_labelled(&app, "deck.cir vs Generated netlist").active);
    let shown = &app.state.model.simulation.source.netlist_content;
    assert!(
        shown.starts_with("--- deck.cir\n+++ Generated netlist\n"),
        "{shown}"
    );
}

/// A save dialog that answers with `self.0`, and writes that reach the disk.
struct SavesTo(std::path::PathBuf);

impl rspice_app_services::workbench::workflows::export_workflow::ExportWorkflowIo for SavesTo {
    fn show_save_dialog(
        &self,
        _config: rspice_app_services::workbench::workflows::export_workflow::SaveDialogConfig<'_>,
    ) -> Result<Option<std::path::PathBuf>, String> {
        Ok(Some(self.0.clone()))
    }

    fn write_text_file(&self, path: &std::path::Path, contents: &str) -> Result<(), String> {
        std::fs::write(path, contents).map_err(|error| error.to_string())
    }

    fn write_bytes_file_observed(
        &self,
        destination: &rspice_app_services::workbench::workflows::export_workflow::ObservedExportDestination,
        contents: &[u8],
        _mime_type: &str,
    ) -> Result<(), String> {
        std::fs::write(destination.path(), contents).map_err(|error| error.to_string())
    }

    fn write_waveform_csv(
        &self,
        _dataset: &rspice_app_services::io::WaveformDataset,
        _path: &std::path::Path,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Export with the deck in front writes the deck as it is in the editor, not
/// the generated netlist, and opens no dialog; with the generated netlist in
/// front it opens the generated netlist's export dialog.
#[test]
fn export_writes_the_deck_in_front_and_the_generated_netlist_behind_its_dialog() {
    use rspice_app_code::workbench::code::commands::SourceCommand;

    let mut app = plan_and_deck_session();
    let edited = DECK.replace("1k", "4k7");
    assert!(netlist_document::edit_deck_file(
        &mut app.state.model,
        &mut app.state.code.netlist,
        edited.clone(),
    ));
    let folder = std::env::temp_dir().join(format!("rspice-deck-export-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("fixture folder");
    let copy = folder.join("copy.cir");
    app.export_workflow_io = Box::new(SavesTo(copy.clone()));

    app.execute_command_key(SourceCommand::ExportNetlist.key());

    assert_eq!(
        std::fs::read_to_string(&copy).expect("the export wrote the deck"),
        edited
    );
    assert!(
        !app.state.code.netlist.export_dialog.open,
        "no dialog for a deck"
    );

    let generated = tab_labelled(&app, "Generated netlist").id;
    assert!(activate_document(&mut app.state, &generated));
    app.execute_command_key(SourceCommand::ExportNetlist.key());
    assert!(
        app.state.code.netlist.export_dialog.open,
        "the generated netlist exports through its dialog"
    );
    std::fs::remove_dir_all(folder).expect("fixture removed");
}

/// Text typed into the generated netlist changes nothing, and the status
/// line says why and where the change goes instead.
#[test]
fn typing_into_the_generated_netlist_says_why() {
    use crate::feature_tests::replay::Replay;
    use egui::accesskit::Role;

    let mut replay = Replay::new();
    replay.app.state.model.schematic.add_component(
        rspice_app_state::state::ComponentType::Resistor,
        rspice_app_state::state::Point::new(0, 0),
    );
    replay.app.state.workbench.activate(Workspace::Netlist);
    replay.frames(Vec::new());
    assert_eq!(replay.app.state.code.netlist.front, NetlistTab::Generated);
    let before = replay
        .app
        .state
        .model
        .simulation
        .source
        .netlist_content
        .as_str()
        .to_owned();
    assert!(!before.is_empty(), "the generated netlist is shown");

    replay.click("Generated netlist viewer", Role::MultilineTextInput);
    replay.type_text("R9");

    assert_eq!(
        replay
            .app
            .state
            .model
            .simulation
            .source
            .netlist_content
            .as_str(),
        before,
        "nothing typed is kept"
    );
    assert_eq!(
        replay.app.state.prompt_text(),
        Some(
            "The generated netlist comes from the schematic. To change it, edit the schematic or add a SPICE directive."
        )
    );
}
