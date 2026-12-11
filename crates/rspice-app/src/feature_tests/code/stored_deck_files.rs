//! Decks the project keeps as text, with the files their include lines
//! read: SPICE files picked together or a ZIP of them, stored or deflated,
//! come in as decks with their files kept by their paths from each deck;
//! such a deck checks and runs reading those files and nothing on a disk,
//! so an absolute path is the error on the line that writes it (NL-8), and
//! the line offers to add the file it names; it goes out again as one ZIP;
//! and on the desktop it is saved as files, and the project keeps it as the
//! file from then on.

use std::io::Write as _;

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
use crate::workbench::app_state::AppState;
use rspice_app_code::workbench::documents::{deck_files, netlist_document};
use rspice_app_code::workbench::workflows::deck_import;
use rspice_app_runs::simulation::controller::SimulationController;
use rspice_app_state::workbench::workspace::Workspace;

const TESTBENCH: &str = "* amplifier testbench\n.include \"models/opamp.inc\"\n.lib \"../lib/corners.lib\" tt\nVDD vdd 0 1.8\nVIN in 0 0.5\nXU1 in out vdd 0 opamp\nRL out 0 {rload}\n.op\n.end\n";
const OPAMP: &str = "* op-amp\n.subckt opamp inp out vdd vss\nRIN inp vss 1meg\nE1 out vss inp vss 2\n.ends opamp\n";
const CORNERS: &str =
    "* corners\n.lib tt\n.param rload=10k\n.endl tt\n.lib ff\n.param rload=5k\n.endl ff\n";

/// The deck in front prepared as Run prepares it and handed to the
/// engine: the netlist the engine reads, or why it was refused.
fn dispatched(state: &mut AppState) -> Result<String, String> {
    state.model.simulation.execution.run_intent =
        rspice_app_state::state::SimulationRunIntent::ManualDeck;
    let mut controller = SimulationController::new();
    controller
        .prepare_deck_run(state)
        .map_err(|error| error.to_string())?;
    let dispatch = controller
        .consume_snapshot_for_dispatch(state)
        .map_err(|error| error.to_string())?;
    Ok(dispatch.executable_netlist().to_owned())
}

/// A deflated ZIP of `files`, each a path in it and its text.
fn deflated(files: &[(&str, &str)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (path, text) in files {
        writer.start_file(*path, options).expect("a member");
        writer.write_all(text.as_bytes()).expect("its text");
    }
    writer.finish().expect("the archive").into_inner()
}

/// The testbench's ZIP: the deck in a folder, its op-amp beside it and its
/// corners library in a folder next to the deck's.
fn testbench_zip() -> Vec<u8> {
    deflated(&[
        ("amp/amp_tb.cir", TESTBENCH),
        ("amp/models/opamp.inc", OPAMP),
        ("lib/corners.lib", CORNERS),
        ("amp/notes.md", "run at 1.8 V\n"),
    ])
}

/// A deflated ZIP comes in as its one deck, the file no other includes,
/// with every other file kept by its path from the deck; it is in front,
/// and runs reading its op-amp and the section of its library it names.
#[test]
fn a_deflated_zip_comes_in_as_its_deck_with_the_files_it_reads_and_runs() {
    let mut state = AppState::default();

    assert!(
        state.import_deck_files(vec![("amp.zip".to_owned(), testbench_zip())]),
        "{:?}",
        state.prompt_text()
    );

    assert_eq!(state.workbench.workspace, Workspace::Netlist);
    let decks = &state.model.workspace.content.decks;
    assert_eq!(decks.len(), 1);
    let stored = decks[0].stored_deck().expect("kept as text");
    assert_eq!(stored.name, "amp_tb.cir");
    assert_eq!(stored.text, TESTBENCH);
    let mut files = stored
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect::<Vec<_>>();
    files.sort_unstable();
    assert_eq!(files, ["lib/corners.lib", "models/opamp.inc", "notes.md"]);
    assert_eq!(state.model.simulation.source.netlist_content, TESTBENCH);

    let netlist = dispatched(&mut state).expect("the deck runs");

    assert!(netlist.contains("E1 out vss inp vss 2"), "{netlist}");
    assert!(netlist.contains(".param rload=10k"), "{netlist}");
    assert!(!netlist.contains("rload=5k"), "{netlist}");
}

/// An absolute include of a deck kept as text is the check's error on that
/// line, and the run refuses with it: nothing is read from a disk (NL-8).
#[test]
fn an_absolute_include_of_a_deck_kept_as_text_is_the_error_on_its_line() {
    let mut app = RSpiceApp::test_instance();
    let deck = "* amp\nV1 a 0 1\n.include \"C:/pdk/models.lib\"\nR1 a 0 1k\n.op\n.end\n";
    assert!(
        app.state
            .import_deck_files(vec![("amp.cir".to_owned(), deck.as_bytes().to_vec())]),
        "{:?}",
        app.state.prompt_text()
    );
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    let said = "C:/pdk/models.lib is outside this deck. Add the file to the deck to use it.";

    let error = app
        .state
        .code
        .netlist
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.message == said)
        .expect("the check finds the line, in plain words");
    // Lines count from zero: the third line, the include.
    assert_eq!(error.line, Some(2), "{error:?}");
    let refused = dispatched(&mut app.state).expect_err("nothing is read from a disk");
    assert!(refused.contains(said), "{refused}");
}

/// A line naming a file the deck kept as text does not keep says so in
/// plain words on that line, and the run refuses with them.
#[test]
fn an_include_the_deck_does_not_keep_is_the_error_on_its_line() {
    let mut app = RSpiceApp::test_instance();
    let deck = "* amp\nV1 a 0 1\n.include \"models/opamp.inc\"\nR1 a 0 1k\n.op\n.end\n";
    assert!(
        app.state
            .import_deck_files(vec![("amp.cir".to_owned(), deck.as_bytes().to_vec())]),
        "{:?}",
        app.state.prompt_text()
    );
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    let said = "models/opamp.inc is not in this deck. Add the file to the deck to use it.";

    let error = app
        .state
        .code
        .netlist
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.message == said)
        .expect("the check finds the line, in plain words");
    assert_eq!(error.line, Some(2), "{error:?}");
    let refused = dispatched(&mut app.state).expect_err("nothing is read from a disk");
    assert!(refused.contains(said), "{refused}");
}

/// Two frames well after the last edit, so the deck in front is checked
/// again as it stands.
fn checked_again(app: &mut RSpiceApp) {
    let ctx = themed_context();
    for time in [100.0, 100.5] {
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DESKTOP)),
                time: Some(time),
                ..Default::default()
            },
            |ui| {
                app.prepare_frame(ui.ctx());
                app.render_frame_chrome(ui);
                app.render_frame_dialogs(ui.ctx());
            },
        );
    }
}

/// The finding that says `said`, once the deck in front is checked.
fn finding_saying(
    app: &mut RSpiceApp,
    said: &str,
) -> rspice_app_state::state::netlist_diagnostics::Diagnostic {
    let ctx = themed_context();
    frame(&ctx, app, DESKTOP);
    frame(&ctx, app, DESKTOP);
    app.state
        .code
        .netlist
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.message == said)
        .cloned()
        .unwrap_or_else(|| panic!("no finding says {said:?}"))
}

/// An absolute include of a deck kept as text offers Add file… on its
/// problem row and as its line's quick fix. The file picked is kept by its
/// name beside the deck, the line names it so, and the deck checks clean
/// and runs reading it.
#[test]
fn add_file_keeps_the_file_an_absolute_include_names_and_the_line_reads_it() {
    let mut app = RSpiceApp::test_instance();
    let deck = "* amp\nV1 a 0 1\n.include \"C:\\pdk\\models\\opamp.inc\"\nXU1 a out a 0 opamp\nR1 out 0 1k\n.op\n.end\n";
    assert!(
        app.state
            .import_deck_files(vec![("amp.cir".to_owned(), deck.as_bytes().to_vec())]),
        "{:?}",
        app.state.prompt_text()
    );
    let error = finding_saying(
        &mut app,
        "C:/pdk/models/opamp.inc is outside this deck. Add the file to the deck to use it.",
    );

    let offered = error
        .canonical
        .quick_fixes
        .first()
        .expect("the row offers a fix");
    assert_eq!(offered.label, "Add file…");
    let request = netlist_document::language::add_file_request_for_finding(
        &app.state.code.netlist,
        error.canonical.diagnostic_id,
    )
    .expect("the fix asks for a file");
    app.state.code.netlist.cursor_line = 2;
    assert_eq!(
        netlist_document::language::preferred_add_file_request(&app.state.code.netlist),
        Some(request.clone()),
        "the line's quick fix is the same offer"
    );
    assert_eq!(request.keep_as, "opamp.inc");

    let said = app
        .state
        .add_deck_file_bytes(&request, "opamp.inc", OPAMP.as_bytes())
        .expect("the file is kept");

    assert_eq!(said, "Added opamp.inc to amp.cir.");
    let stored = app.state.model.workspace.content.decks[0]
        .stored_deck()
        .expect("kept as text");
    assert_eq!(stored.text.lines().nth(2), Some(".include \"opamp.inc\""));
    let files = stored
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.text.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(files, [("opamp.inc", OPAMP)]);
    checked_again(&mut app);
    let errors = app
        .state
        .code
        .netlist
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.severity == rspice_vocabulary::diagnostics::DiagnosticSeverity::Error
        })
        .map(|diagnostic| diagnostic.message.clone())
        .collect::<Vec<_>>();
    assert!(errors.is_empty(), "{errors:?}");
    let netlist = dispatched(&mut app.state).expect("the deck runs");
    assert!(netlist.contains("E1 out vss inp vss 2"), "{netlist}");
}

/// A relative include the deck kept as text lacks offers Add file…; the
/// file picked is kept where the line reads it, the line is left as
/// written, and a file of other text is not put over it.
#[test]
fn add_file_keeps_a_missing_include_where_its_line_reads_it() {
    let mut app = RSpiceApp::test_instance();
    let deck = "* amp\nV1 a 0 1\n.include \"models/opamp.inc\"\nXU1 a out a 0 opamp\nR1 out 0 1k\n.op\n.end\n";
    assert!(
        app.state
            .import_deck_files(vec![("amp.cir".to_owned(), deck.as_bytes().to_vec())])
    );
    let error = finding_saying(
        &mut app,
        "models/opamp.inc is not in this deck. Add the file to the deck to use it.",
    );
    let request = netlist_document::language::add_file_request_for_finding(
        &app.state.code.netlist,
        error.canonical.diagnostic_id,
    )
    .expect("the fix asks for a file");
    assert_eq!(
        (request.keep_as.as_str(), request.rewrite_to.as_deref()),
        ("models/opamp.inc", None)
    );

    app.state
        .add_deck_file_bytes(&request, "opamp.inc", OPAMP.as_bytes())
        .expect("the file is kept");

    let stored = app.state.model.workspace.content.decks[0]
        .stored_deck()
        .expect("kept as text");
    assert_eq!(stored.text, deck);
    assert_eq!(stored.files[0].path, "models/opamp.inc");
    let refused = app
        .state
        .add_deck_file_bytes(&request, "other.inc", b"* other\n")
        .expect_err("a file of other text is not put over it");
    assert!(
        refused.contains("already keeps models/opamp.inc"),
        "{refused}"
    );
    let netlist = dispatched(&mut app.state).expect("the deck runs");
    assert!(netlist.contains("E1 out vss inp vss 2"), "{netlist}");
}

/// A `.loadbias` card naming a file the deck kept as text does not keep is
/// the error on its line, offering Add file… as a missing include does; the
/// file picked is kept where the card reads it, the deck checks clean, and
/// its run starts from the file's cards.
#[test]
fn a_loadbias_file_the_deck_does_not_keep_offers_add_file_on_its_line() {
    let mut app = RSpiceApp::test_instance();
    let deck = "* rc\nV1 in 0 1\nR1 in out 1k\nC1 out 0 1u\n.loadbias bias/start.txt\n.op\n.end\n";
    assert!(
        app.state
            .import_deck_files(vec![("rc.cir".to_owned(), deck.as_bytes().to_vec())])
    );
    let error = finding_saying(
        &mut app,
        "bias/start.txt is not in this deck. Add the file to the deck to use it.",
    );
    assert_eq!(error.line, Some(4), "{error:?}");
    assert_eq!(
        error
            .canonical
            .quick_fixes
            .first()
            .map(|fix| fix.label.as_str()),
        Some("Add file…")
    );
    let request = netlist_document::language::add_file_request_for_finding(
        &app.state.code.netlist,
        error.canonical.diagnostic_id,
    )
    .expect("the fix asks for a file");
    assert_eq!(
        (request.keep_as.as_str(), request.rewrite_to.as_deref()),
        ("bias/start.txt", None)
    );

    app.state
        .add_deck_file_bytes(&request, "start.txt", b".nodeset V(out)=0.5\n")
        .expect("the file is kept");

    checked_again(&mut app);
    let errors = app
        .state
        .code
        .netlist
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.severity == rspice_vocabulary::diagnostics::DiagnosticSeverity::Error
        })
        .map(|diagnostic| diagnostic.message.clone())
        .collect::<Vec<_>>();
    assert!(errors.is_empty(), "{errors:?}");
    let netlist = dispatched(&mut app.state).expect("the deck runs");
    assert!(netlist.contains("\n.nodeset V(out)=0.5\n"), "{netlist}");
}

/// Each line naming a file the deck kept as text does not keep offers Add
/// file… for its own file, and the other line still does once one is added.
#[test]
fn every_include_the_deck_does_not_keep_offers_add_file_on_its_line() {
    let mut app = RSpiceApp::test_instance();
    let deck = "* amp\nV1 a 0 1\n.include \"models/opamp.inc\"\n.include \"models/load.inc\"\n\
                XU1 a out a 0 opamp\nR1 out 0 1k\n.op\n.end\n";
    assert!(
        app.state
            .import_deck_files(vec![("amp.cir".to_owned(), deck.as_bytes().to_vec())])
    );
    let lacking =
        |name: &str| format!("{name} is not in this deck. Add the file to the deck to use it.");
    let findings = ["models/opamp.inc", "models/load.inc"]
        .map(|name| finding_saying(&mut app, &lacking(name)));
    assert_eq!(
        findings.each_ref().map(|finding| finding.line),
        [Some(2), Some(3)]
    );
    let requests = findings.each_ref().map(|finding| {
        netlist_document::language::add_file_request_for_finding(
            &app.state.code.netlist,
            finding.canonical.diagnostic_id,
        )
        .expect("each line asks for its file")
    });
    assert_eq!(
        requests.each_ref().map(|request| request.keep_as.as_str()),
        ["models/opamp.inc", "models/load.inc"]
    );

    app.state
        .add_deck_file_bytes(&requests[0], "opamp.inc", OPAMP.as_bytes())
        .expect("the file is kept");
    checked_again(&mut app);

    let load = finding_saying(&mut app, &lacking("models/load.inc"));
    assert_eq!(load.line, Some(3));
    assert!(
        netlist_document::language::add_file_request_for_finding(
            &app.state.code.netlist,
            load.canonical.diagnostic_id,
        )
        .is_some(),
        "the other line still asks for its file"
    );
}

/// Files picked together come in as the decks among them, each a file no
/// other includes, and each keeps the files that are no deck: a deck one of
/// them includes is no deck of its own.
#[test]
fn picked_files_come_in_as_the_decks_no_other_file_includes() {
    let decks = deck_import::import_files(
        vec![
            (
                "tb.cir".to_owned(),
                b"* tb\n.include \"stage.cir\"\n.op\n.end\n".to_vec(),
            ),
            ("stage.cir".to_owned(), b"R1 a 0 1k\n".to_vec()),
            (
                "other.sp".to_owned(),
                b"* other\nV1 a 0 1\n.op\n.end\n".to_vec(),
            ),
        ],
        AppState::default().workbench.messages(),
    )
    .expect("decks");

    let names = decks
        .iter()
        .map(|deck| deck.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["tb.cir", "other.sp"]);
    for deck in &decks {
        let files = deck
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(files, ["stage.cir"], "{}", deck.name);
    }
}

/// A deck kept as text goes out alone, as its own text, or as one ZIP of
/// itself and its files, which comes in again as the same deck.
#[test]
fn a_deck_kept_as_text_exports_alone_or_as_a_zip_of_it_and_its_files() {
    let mut state = AppState::default();
    assert!(state.import_deck_files(vec![("amp.zip".to_owned(), testbench_zip())]));

    let messages = state.workbench.messages();
    let (name, alone) =
        deck_files::export_stored_deck(&state.model, &state.code.netlist, false, messages)
            .expect("the deck");
    let (zip_name, zip) =
        deck_files::export_stored_deck(&state.model, &state.code.netlist, true, messages)
            .expect("the deck and its files");

    assert_eq!(name, "amp_tb.cir");
    assert_eq!(alone, TESTBENCH.as_bytes());
    assert_eq!(zip_name, "amp_tb.zip");
    let kept = state.model.workspace.content.decks[0]
        .stored_deck()
        .expect("kept as text")
        .clone();
    assert_eq!(
        deck_import::import_files(vec![(zip_name, zip)], state.workbench.messages())
            .expect("in again"),
        vec![kept]
    );
}

/// In the browser a deck of the project that is a file on the desktop is
/// named with its path, for the desktop to edit and run; on the desktop it
/// is the file itself.
#[test]
fn a_deck_that_is_a_file_is_named_with_its_path_in_the_browser() {
    let mut state = AppState::default();
    let path = std::env::temp_dir().join("amp_tb.cir");
    let deck = rspice_app_state::state::ProjectDeck::for_file(&path, None);
    let id = deck.id;
    state.model.workspace.content.decks.push(deck);
    state.code.netlist.unreadable_deck = Some(id);

    let shown = deck_files::desktop_deck_in(&state.model, &state.code.netlist, true)
        .expect("the browser names it");

    assert_eq!(shown.name, "amp_tb.cir");
    assert_eq!(shown.path, path);
    assert!(deck_files::desktop_deck_in(&state.model, &state.code.netlist, false).is_none());
}

/// On the desktop, Save as files writes the deck and each file kept with
/// it where the deck's lines read it from there, a file above the deck's
/// folder in the folder above; the project then keeps the deck as the
/// file, and the run reads it and its files from the disk.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn save_as_files_writes_each_file_where_the_deck_reads_it_and_the_project_keeps_the_file() {
    let mut state = AppState::default();
    assert!(state.import_deck_files(vec![("amp.zip".to_owned(), testbench_zip())]));
    let folder = rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir("decks");
    let path = folder.join("amp").join("amp_tb.cir");

    assert!(state.save_deck_as_at(&path), "{:?}", state.prompt_text());

    assert_eq!(std::fs::read_to_string(&path).expect("the deck"), TESTBENCH);
    let read = |at: &[&str]| {
        std::fs::read_to_string(at.iter().fold(folder.clone(), |path, part| path.join(part)))
    };
    assert_eq!(
        read(&["amp", "models", "opamp.inc"]).expect("the op-amp"),
        OPAMP
    );
    assert_eq!(
        read(&["lib", "corners.lib"]).expect("../lib/corners.lib"),
        CORNERS
    );
    assert_eq!(
        read(&["amp", "notes.md"]).expect("beside the deck"),
        "run at 1.8 V\n"
    );
    assert!(read(&["amp", "lib", "corners.lib"]).is_err());
    let content = &state.model.workspace.content;
    assert!(content.decks[0].is_file(&path, content.project.data_root()));
    let open = state.code.netlist.open_deck.as_ref().expect("open");
    assert!(!open.is_stored());
    assert_eq!(open.root.path, path);
    let netlist = dispatched(&mut state).expect("the deck runs from the disk");
    assert!(netlist.contains("E1 out vss inp vss 2"), "{netlist}");
    assert!(netlist.contains(".param rload=10k"), "{netlist}");
}

/// A line that reaches above the top of the disk from where the deck is
/// saved is refused, naming the line, and nothing is written.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn save_as_files_refuses_a_line_that_reaches_above_the_disk() {
    let above = "../".repeat(64);
    let deck = format!("* deep\n.include \"{above}stage.inc\"\n.op\n.end\n");
    let mut state = AppState::default();
    assert!(state.import_deck_files(vec![
        ("deep.cir".to_owned(), deck.into_bytes()),
        ("stage.inc".to_owned(), b"R1 a 0 1k\n".to_vec()),
    ]));
    let folder = rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir("decks");
    let path = folder.join("deep.cir");

    assert!(!state.save_deck_as_at(&path));

    let said = format!("{:?}", state.raised_notices());
    assert!(said.contains("Deck not saved"), "{said}");
    assert!(said.contains("Line 2 of deep.cir"), "{said}");
    assert!(said.contains("above the top of the disk"), "{said}");
    assert!(!path.exists());
    assert!(
        state
            .code
            .netlist
            .open_deck
            .as_ref()
            .expect("open")
            .is_stored()
    );
}
