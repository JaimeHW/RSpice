//! A deck read away from the frame, as the application reads one: the first
//! frame after the read opens it, and its tab is in front at once, saying it
//! is reading, whether it was opened from disk or from the project's list.
//! A file that is not there is refused at once, and one that does not read
//! as text leaves nothing behind.

#![cfg(not(target_arch = "wasm32"))]

use std::time::{Duration, Instant};

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
use rspice_app_code::workbench::documents::deck_files;
use rspice_app_code::workbench::documents::netlist_document::NetlistTab;
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_state::state::{ProjectDeck, StoredDeck, TextEncoding};
use rspice_app_state::workbench::workspace::Workspace;

const FILE_DECK: &str = "* read away\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n";
const KEPT_DECK: &str = "* kept\nV1 in 0 1\nR1 in 0 2k\n.op\n.end\n";

/// Frames until the deck being read is open.
fn until_open(ctx: &egui::Context, app: &mut RSpiceApp) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while app.state.code.netlist.decks.is_empty()
        || !app.state.code.netlist.reading_decks.is_empty()
    {
        assert!(Instant::now() < deadline, "the deck never opened");
        frame(ctx, app, DESKTOP);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Frames until the deck file being read before it opens is taken.
fn until_taken(ctx: &egui::Context, app: &mut RSpiceApp) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while app.state.shell.opening_deck.is_some() {
        assert!(Instant::now() < deadline, "the read never ended");
        frame(ctx, app, DESKTOP);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A deck file opened in a project of its own, then a deck the project
/// keeps opened from its list: each one's tab is in front at once, reading,
/// and a later frame shows its text.
#[test]
fn a_deck_read_away_from_the_frame_opens_on_a_later_frame() {
    deck_files::read_decks_away_here();
    let folder = unique_temp_dir("deck-read-away");
    let file = folder.join("away.cir");
    std::fs::write(&file, FILE_DECK).expect("the deck file");
    let mut app = RSpiceApp::test_instance();
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);

    assert!(
        !app.state.open_deck_at(&folder.join("absent.cir"), true),
        "a file that is not there is refused"
    );
    assert!(app.state.model.workspace.content.decks.is_empty());

    assert!(
        app.state.open_deck_at(&file, true),
        "{:?}",
        app.state.prompt_text()
    );
    assert!(app.state.code.netlist.decks.is_empty(), "read on the frame");
    let id = app.state.model.workspace.content.decks[0].id;
    assert_eq!(app.state.code.netlist.front, NetlistTab::Deck(id));
    assert!(deck_files::reading_in_front(&app.state.code.netlist));
    until_open(&ctx, &mut app);
    frame(&ctx, &mut app, DESKTOP);
    assert_eq!(
        app.state.model.simulation.source.netlist_content.as_str(),
        FILE_DECK
    );
    assert_eq!(app.state.code.netlist.front, NetlistTab::Deck(id));
    assert!(app.state.code.netlist.reading_decks.is_empty());

    let deck = ProjectDeck::stored(StoredDeck {
        name: "kept.cir".to_owned(),
        text: KEPT_DECK.into(),
        encoding: TextEncoding::Utf8,
        files: Vec::new(),
    });
    let kept = deck.id;
    app.state.model.workspace.content.decks.push(deck);
    let messages = app.state.workbench.messages();
    let state = &mut app.state;
    deck_files::open_deck_by_id(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        kept,
        messages,
    )
    .expect("the kept deck opens");
    app.state.workbench.activate(Workspace::Netlist);
    assert!(
        !app.state.code.netlist.decks.contains(kept),
        "read on the frame"
    );
    assert_eq!(app.state.code.netlist.front, NetlistTab::Deck(kept));
    until_open(&ctx, &mut app);
    frame(&ctx, &mut app, DESKTOP);
    assert_eq!(
        app.state.model.simulation.source.netlist_content.as_str(),
        KEPT_DECK
    );
    assert_eq!(app.state.code.netlist.front, NetlistTab::Deck(kept));
    let _ = std::fs::remove_dir_all(folder);
}

/// A file that opens but does not read as text shows its tab, reading, and
/// is refused once it is read, naming it: its tab goes; opened with no
/// project open it leaves no project, and opened into a project it leaves
/// the project's decks, its open deck and the deck in front as they were.
#[test]
fn a_deck_that_does_not_decode_leaves_no_tab_and_no_project() {
    deck_files::read_decks_away_here();
    let folder = unique_temp_dir("deck-not-text");
    let garbled = folder.join("garbled.cir");
    // A UTF-8 byte order mark over bytes that are not UTF-8.
    std::fs::write(&garbled, [0xef, 0xbb, 0xbf, 0xc3, 0x28]).expect("the garbled file");
    let file = folder.join("away.cir");
    std::fs::write(&file, FILE_DECK).expect("the deck file");
    let mut app = RSpiceApp::test_instance();
    app.state.close_project_session();
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    assert!(!app.state.platform.project_lifecycle.is_open());

    assert!(app.state.open_deck_at(&garbled, true));
    assert!(deck_files::reading_in_front(&app.state.code.netlist));
    until_taken(&ctx, &mut app);
    frame(&ctx, &mut app, DESKTOP);
    assert!(
        !app.state.platform.project_lifecycle.is_open(),
        "no project is left for it"
    );
    assert!(app.state.model.workspace.content.decks.is_empty());
    assert!(
        app.state.code.netlist.reading_decks.is_empty(),
        "its tab goes"
    );
    let raised = app.state.raised_notices();
    assert!(
        raised
            .iter()
            .any(|(title, said)| title == "Deck not opened" && said.contains("garbled.cir")),
        "{raised:?}"
    );

    assert!(app.state.open_deck_at(&file, true));
    until_open(&ctx, &mut app);
    let id = app.state.model.workspace.content.decks[0].id;
    assert!(app.state.open_deck_at(&garbled, false));
    assert!(deck_files::reading_in_front(&app.state.code.netlist));
    until_taken(&ctx, &mut app);
    frame(&ctx, &mut app, DESKTOP);
    assert!(app.state.platform.project_lifecycle.is_open());
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .decks
            .iter()
            .map(|deck| deck.id)
            .collect::<Vec<_>>(),
        [id],
        "the project does not list it"
    );
    assert_eq!(
        app.state.code.netlist.decks.first().map(|deck| deck.id),
        Some(id)
    );
    assert_eq!(
        app.state.model.simulation.source.netlist_content.as_str(),
        FILE_DECK
    );
    assert_eq!(app.state.code.netlist.front, NetlistTab::Deck(id));
    let raised = app.state.raised_notices();
    assert!(
        raised
            .iter()
            .any(|(title, said)| title == "Deck not opened" && said.contains("garbled.cir")),
        "{raised:?}"
    );
    let _ = std::fs::remove_dir_all(folder);
}

/// An include opened from a deck has its tab in front at once, saying it is
/// reading, and a later frame puts its text there with the caret on the line
/// asked for meanwhile. A tab closed as it reads stays closed, and a file
/// that does not read as text is refused by name and leaves the deck in
/// front.
#[test]
fn an_include_read_away_from_the_frame_lands_on_the_line_asked_for() {
    use super::netlist_document::painted_text;
    use rspice_app_workbench::workbench::chrome::document_bar::{
        close_document, visible_documents,
    };
    const MODELS: &str = "* models\n.model d1 d\n.model d2 d\n.model d3 d\n";

    let folder = unique_temp_dir("include-read-away");
    let deck = folder.join("amp.cir");
    std::fs::write(&deck, "* amp\n.include models.inc\nR1 a 0 1k\n.op\n.end\n").expect("the deck");
    let models = folder.join("models.inc");
    std::fs::write(&models, MODELS).expect("the include");
    let other = folder.join("other.inc");
    std::fs::write(&other, MODELS).expect("another include");
    let garbled = folder.join("garbled.inc");
    std::fs::write(&garbled, [0xef, 0xbb, 0xbf, 0xc3, 0x28]).expect("the garbled include");
    let mut app = RSpiceApp::test_instance();
    let ctx = themed_context();
    assert!(app.state.open_deck_at(&deck, true));
    frame(&ctx, &mut app, DESKTOP);
    let id = app.state.code.netlist.decks.first().expect("the deck").id;
    deck_files::read_decks_away_here();

    let show = |app: &mut RSpiceApp, path: &std::path::Path, line: usize| {
        let messages = app.state.workbench.messages();
        let state = &mut app.state;
        deck_files::show_include(
            &mut state.model,
            &mut state.code.netlist,
            &mut state.code.netlist_open_documents,
            id,
            path,
            messages,
        )
        .expect("its tab opens");
        state.code.netlist.cursor_line = line - 1;
        state.code.netlist.requested_line = Some(line);
    };
    let until_read = |app: &mut RSpiceApp| {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !app.state.code.netlist.reading_includes.is_empty() {
            assert!(Instant::now() < deadline, "the read never ended");
            frame(&ctx, app, DESKTOP);
            std::thread::sleep(Duration::from_millis(2));
        }
        frame(&ctx, app, DESKTOP);
    };

    let hold = deck_files::hold_next_deck_read();
    show(&mut app, &models, 3);
    let painted = painted_text(&frame(&ctx, &mut app, DESKTOP));
    assert!(deck_files::reading_in_front(&app.state.code.netlist));
    assert!(painted.contains("models.inc"), "{painted}");
    assert!(painted.contains("Reading"), "{painted}");
    drop(hold);
    until_read(&mut app);
    assert_eq!(
        app.state.model.simulation.source.netlist_content.as_str(),
        MODELS
    );
    assert_eq!(app.state.code.netlist.cursor_line, 2);

    let hold = deck_files::hold_next_deck_read();
    show(&mut app, &other, 1);
    frame(&ctx, &mut app, DESKTOP);
    let reading = app.state.code.netlist.reading_includes[0].tab();
    let documents = visible_documents(&app.state);
    close_document(&mut app.state, &reading, &documents);
    frame(&ctx, &mut app, DESKTOP);
    drop(hold);
    assert!(app.state.code.netlist.reading_includes.is_empty());
    // The tab beside the closed one comes to the front, as for any tab.
    let front = app.state.code.netlist.front.include().map(str::to_owned);
    assert_eq!(front.as_deref(), models.to_str());

    show(&mut app, &garbled, 1);
    until_read(&mut app);
    assert_eq!(app.state.code.netlist.front, NetlistTab::Deck(id));
    let raised = app.state.raised_notices();
    assert!(
        raised
            .iter()
            .any(|(title, said)| title == "Include not opened" && said.contains("garbled.inc")),
        "{raised:?}"
    );
    let _ = std::fs::remove_dir_all(folder);
}
