//! Save, Don't save or Cancel, asked before unsaved work in a deck's files
//! is left behind, driven through the document bar and the dialog.
#![cfg(not(target_arch = "wasm32"))]

use super::netlist_workflow::{Folder, dispatched};
use super::veriloga_import::click;
use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
use crate::workbench::examples::hierarchy_reference;
use rspice_app_code::workbench::documents::{deck_files, netlist_document::edit_deck_file};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::chrome::document_bar::{close_document, visible_documents};
use std::fs;

const DECK: &str =
    "* include\n.include models.inc\nV1 in 0 1\nR1 in a 1k\nD1 a 0 dmod\n.op\n.end\n";
const MODEL: &str = ".model dmod d is=1e-14\n";
const CHANGED: &str = ".model dmod d is=3e-14\n";

/// A project with a design, so the deck's tab sits beside the generated
/// netlist's and can close, and the deck `main.cir`, which reads
/// `models.inc`, open in it.
fn setup() -> (RSpiceApp, Folder) {
    let folder = Folder::new();
    let path = folder.write("main.cir", DECK);
    folder.write("models.inc", MODEL);
    let mut app = RSpiceApp::test_instance();
    app.state = hierarchy_reference::build().state;
    let new_project = !app.state.platform.project_lifecycle.is_open();
    assert!(
        app.state.open_deck_at(&path, new_project),
        "{:?}",
        app.state.prompt_text()
    );
    app.state.workbench.activate(Workspace::Netlist);
    // The page's first frame generates the design's netlist, whose tab
    // comes first.
    frame(&themed_context(), &mut app, DESKTOP);
    assert_eq!(tabs(&app)[0], "Generated netlist", "{:?}", tabs(&app));
    (app, folder)
}

/// Bring `models.inc` to the front on its tab.
fn show_models(app: &mut RSpiceApp, folder: &Folder) {
    let state = &mut app.state;
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        &folder.0.join("models.inc"),
        state.workbench.messages(),
    )
    .unwrap();
}

/// Bring `models.inc` to the front on its tab and type `text` into it.
fn edit_include(app: &mut RSpiceApp, folder: &Folder, text: &str) {
    show_models(app, folder);
    let state = &mut app.state;
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        text.to_owned()
    ));
}

/// Bring the deck to the front and type `text` into it.
fn edit_deck(app: &mut RSpiceApp, text: &str) {
    let state = &mut app.state;
    assert!(deck_files::show_deck(
        &mut state.model,
        &mut state.code.netlist
    ));
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        text.to_owned()
    ));
}

/// The Netlist page's tabs, by their names.
fn tabs(app: &RSpiceApp) -> Vec<String> {
    visible_documents(&app.state)
        .into_iter()
        .map(|document| document.name)
        .collect()
}

/// Close the tab named `name` as its close mark does; whether it closed.
fn close(app: &mut RSpiceApp, name: &str) -> bool {
    let documents = visible_documents(&app.state);
    let tab = documents
        .iter()
        .find(|document| document.name == name)
        .unwrap_or_else(|| panic!("no tab {name}: {:?}", tabs(app)))
        .id
        .clone();
    close_document(&mut app.state, &tab, &documents)
}

fn deck(app: &RSpiceApp) -> &deck_files::OpenDeck {
    app.state.code.netlist.open_deck.as_ref().unwrap()
}

/// The question's title, as the dialog shows it.
fn question(app: &RSpiceApp) -> String {
    let choice = app.state.code.deck_choice.as_deref().expect("a question");
    choice
        .words(&app.state.code.netlist, app.state.workbench.messages())
        .0
}

#[test]
fn closing_an_edited_include_asks_and_dont_save_keeps_the_file_on_disk() {
    let (mut app, folder) = setup();
    edit_include(&mut app, &folder, CHANGED);

    assert!(
        !close(&mut app, "models.inc"),
        "the tab waits for the answer"
    );
    assert!(app.state.deck_review_open());
    assert_eq!(question(&app), "Save changes to models.inc?");
    assert!(tabs(&app).contains(&"models.inc".to_owned()));

    click(&themed_context(), &mut app, "Don't save");

    assert!(!app.state.deck_review_open());
    assert!(!tabs(&app).contains(&"models.inc".to_owned()));
    assert!(deck(&app).includes.is_empty(), "the edit went with the tab");
    let netlist = dispatched(&mut app.state).expect("the deck runs");
    assert!(!netlist.contains("3e-14"), "{netlist}");
    assert_eq!(
        fs::read_to_string(folder.0.join("models.inc")).unwrap(),
        MODEL
    );
}

#[test]
fn cancel_keeps_the_tab_and_its_edit() {
    let (mut app, folder) = setup();
    edit_include(&mut app, &folder, CHANGED);

    assert!(!close(&mut app, "models.inc"));
    click(&themed_context(), &mut app, "Cancel");

    assert!(app.state.code.deck_choice.is_none());
    assert!(tabs(&app).contains(&"models.inc".to_owned()));
    let include = &deck(&app).includes[0];
    assert!(include.dirty && include.text == CHANGED);
    assert_eq!(
        fs::read_to_string(folder.0.join("models.inc")).unwrap(),
        MODEL
    );
}

#[test]
fn closing_the_deck_tab_asks_for_every_edited_file_of_the_deck() {
    let (mut app, folder) = setup();
    edit_include(&mut app, &folder, CHANGED);
    let edited = DECK.replace("1k", "2k");
    edit_deck(&mut app, &edited);

    assert!(!close(&mut app, "main.cir"));
    assert_eq!(question(&app), "Save changes to main.cir and 1 other file?");
    assert_eq!(
        app.state.code.deck_choice.as_deref().unwrap().files,
        [None, Some(deck(&app).includes[0].key())]
    );

    click(&themed_context(), &mut app, "Don't save");

    let names = tabs(&app);
    assert!(
        !names.contains(&"main.cir".to_owned()) && !names.contains(&"models.inc".to_owned()),
        "{names:?}"
    );
    let deck = deck(&app);
    assert_eq!(deck.root.text, DECK, "the deck is read again from disk");
    assert!(!deck.root.dirty && deck.includes.is_empty());
    assert_eq!(fs::read_to_string(folder.0.join("main.cir")).unwrap(), DECK);
    assert_eq!(
        fs::read_to_string(folder.0.join("models.inc")).unwrap(),
        MODEL
    );
}

/// A file deleted on disk holds the only copy of its text, so its tab asks
/// as an edited one does, though nothing was typed into it.
#[test]
fn closing_an_include_deleted_on_disk_asks() {
    let (mut app, folder) = setup();
    show_models(&mut app, &folder);
    fs::remove_file(folder.0.join("models.inc")).unwrap();
    let ctx = themed_context();
    app.state.workbench.activate(Workspace::Design);
    frame(&ctx, &mut app, DESKTOP);
    app.state.workbench.activate(Workspace::Netlist);
    frame(&ctx, &mut app, DESKTOP);
    let include = &deck(&app).includes[0];
    assert!(include.deleted && !include.dirty);

    assert!(!close(&mut app, "models.inc (deleted)"));
    assert_eq!(question(&app), "Save changes to models.inc?");
    click(&ctx, &mut app, "Don't save");

    assert!(!tabs(&app).iter().any(|tab| tab.starts_with("models.inc")));
    assert!(!folder.0.join("models.inc").exists());
}
