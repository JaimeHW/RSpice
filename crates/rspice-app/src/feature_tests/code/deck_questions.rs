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
const OTHER: &str = "* filter\nV1 in 0 1\nR1 in out 1k\nC1 out 0 1n\n.tran 1u\n.end\n";

/// A project with a design, so the deck's tab sits beside the generated
/// netlist's and can close, and two decks: `other.cir`, and `main.cir`,
/// which reads `models.inc`, open in front.
fn setup() -> (RSpiceApp, Folder) {
    let folder = Folder::new();
    let other = folder.write("other.cir", OTHER);
    let path = folder.write("main.cir", DECK);
    folder.write("models.inc", MODEL);
    let mut app = RSpiceApp::test_instance();
    app.state = hierarchy_reference::build().state;
    for deck in [&other, &path] {
        let new_project = !app.state.platform.project_lifecycle.is_open();
        assert!(
            app.state.open_deck_at(deck, new_project),
            "{:?}",
            app.state.prompt_text()
        );
    }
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
    let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        deck_id,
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
    let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
    assert!(deck_files::show_deck(
        &mut state.model,
        &mut state.code.netlist,
        deck_id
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

fn deck(app: &RSpiceApp) -> deck_files::DeckFiles {
    app.state.code.netlist.decks.first_snapshot().unwrap()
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

/// Save on an include's tab writes that include and nothing else, though
/// the deck holds edits too, and the tab closes once it is written.
#[test]
fn closing_an_edited_include_and_saving_writes_only_it_then_closes() {
    let (mut app, folder) = setup();
    let edited = DECK.replace("1k", "2k");
    edit_deck(&mut app, &edited);
    edit_include(&mut app, &folder, CHANGED);

    assert!(!close(&mut app, "models.inc"));
    assert_eq!(question(&app), "Save changes to models.inc?");
    let ctx = themed_context();
    click(&ctx, &mut app, "Save");
    frame(&ctx, &mut app, DESKTOP);

    assert_eq!(
        fs::read_to_string(folder.0.join("models.inc")).unwrap(),
        CHANGED
    );
    assert_eq!(
        fs::read_to_string(folder.0.join("main.cir")).unwrap(),
        DECK,
        "the deck is not saved"
    );
    assert!(deck(&app).root.dirty && deck(&app).root.text == edited);
    assert!(app.state.code.deck_choice.is_none());
    assert!(
        !tabs(&app).contains(&"models.inc".to_owned()),
        "{:?}",
        tabs(&app)
    );
}

/// Save on the deck's tab writes every file the question names, and the
/// deck's tab and its include's close.
#[test]
fn closing_the_deck_tab_and_saving_writes_every_file_named() {
    let (mut app, folder) = setup();
    edit_include(&mut app, &folder, CHANGED);
    let edited = DECK.replace("1k", "2k");
    edit_deck(&mut app, &edited);

    assert!(!close(&mut app, "main.cir"));
    let ctx = themed_context();
    click(&ctx, &mut app, "Save");
    frame(&ctx, &mut app, DESKTOP);

    assert_eq!(
        fs::read_to_string(folder.0.join("main.cir")).unwrap(),
        edited
    );
    assert_eq!(
        fs::read_to_string(folder.0.join("models.inc")).unwrap(),
        CHANGED
    );
    let names = tabs(&app);
    assert!(
        !names.contains(&"main.cir".to_owned()) && !names.contains(&"models.inc".to_owned()),
        "{names:?}"
    );
}

/// Save writes an include deleted on disk where it was, as it was.
#[test]
fn saving_an_include_deleted_on_disk_writes_it_again() {
    let (mut app, folder) = setup();
    show_models(&mut app, &folder);
    fs::remove_file(folder.0.join("models.inc")).unwrap();
    let ctx = themed_context();
    app.state.workbench.activate(Workspace::Design);
    frame(&ctx, &mut app, DESKTOP);
    app.state.workbench.activate(Workspace::Netlist);
    frame(&ctx, &mut app, DESKTOP);

    assert!(!close(&mut app, "models.inc (deleted)"));
    click(&ctx, &mut app, "Save");
    frame(&ctx, &mut app, DESKTOP);

    assert_eq!(
        fs::read_to_string(folder.0.join("models.inc")).unwrap(),
        MODEL
    );
    assert!(!tabs(&app).iter().any(|tab| tab.starts_with("models.inc")));
}

/// A save that fails leaves the tab open with its edit, and says why.
#[test]
fn a_failed_save_keeps_the_tab_and_its_edit() {
    let (mut app, folder) = setup();
    edit_include(&mut app, &folder, CHANGED);
    let path = folder.0.join("models.inc");
    let before = fs::metadata(&path).unwrap().permissions();
    let mut read_only = before.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&path, read_only).unwrap();

    assert!(!close(&mut app, "models.inc"));
    let ctx = themed_context();
    click(&ctx, &mut app, "Save");
    frame(&ctx, &mut app, DESKTOP);
    fs::set_permissions(&path, before).unwrap();

    assert_eq!(fs::read_to_string(&path).unwrap(), MODEL);
    assert!(app.state.code.deck_choice.is_none());
    assert!(tabs(&app).contains(&"models.inc".to_owned()));
    assert!(deck(&app).includes[0].dirty);
    assert_eq!(
        super::notices_said(&mut app)
            .into_iter()
            .map(|(title, _)| title)
            .collect::<Vec<_>>(),
        ["File not saved"]
    );
}

/// Don't save on an include lets its Undo steps go with it: Undo then
/// changes the deck's own step and nothing of the include, which stays
/// closed and as it is on disk.
#[test]
fn after_dont_save_on_an_include_undo_touches_nothing_of_it() {
    use rspice_app_code::workbench::documents::netlist_document::{
        OwnedNetlistReplacement, replace_deck_files, undo_netlist_edit,
    };
    let (mut app, folder) = setup();
    let edited = DECK.replace("1k", "2k");
    let messages = app.state.workbench.messages();
    let state = &mut app.state;
    let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
    assert!(deck_files::show_deck(
        &mut state.model,
        &mut state.code.netlist,
        deck_id
    ));
    replace_deck_files(
        &mut state.model,
        &mut state.code.netlist,
        vec![OwnedNetlistReplacement::root(DECK, edited.clone(), 1)],
        messages,
    )
    .unwrap();
    show_models(&mut app, &folder);
    let key = deck(&app).includes[0].key();
    let state = &mut app.state;
    replace_deck_files(
        &mut state.model,
        &mut state.code.netlist,
        vec![OwnedNetlistReplacement::dependency(
            key,
            MODEL,
            CHANGED.to_owned(),
            1,
        )],
        messages,
    )
    .unwrap();
    assert!(deck(&app).includes[0].dirty);

    assert!(!close(&mut app, "models.inc"));
    click(&themed_context(), &mut app, "Don't save");

    let state = &mut app.state;
    assert!(undo_netlist_edit(&mut state.model, &mut state.code.netlist, messages).is_ok());
    assert_eq!(deck(&app).root.text, DECK, "the deck's step was undone");
    let state = &mut app.state;
    assert_eq!(
        undo_netlist_edit(&mut state.model, &mut state.code.netlist, messages),
        Ok(None),
        "no step of the include is left"
    );
    assert!(deck(&app).includes.is_empty());
    assert_eq!(
        fs::read_to_string(folder.0.join("models.inc")).unwrap(),
        MODEL
    );
}

/// The name of the open deck's file.
fn open_deck_name(app: &RSpiceApp) -> String {
    deck(app).root.name()
}

/// The question's title and sentence.
fn said(app: &RSpiceApp) -> (String, String) {
    let (title, sentence, _) = app
        .state
        .code
        .deck_choice
        .as_deref()
        .expect("a question")
        .words(&app.state.code.netlist, app.state.workbench.messages());
    (title, sentence)
}

/// `main.cir` edited, and `other.cir` asked to open over it; the edited
/// text.
fn another_deck_asked_for(app: &mut RSpiceApp, folder: &Folder) -> String {
    let edited = DECK.replace("1k", "2k");
    edit_deck(app, &edited);
    assert!(!app.state.open_deck_at(&folder.0.join("other.cir"), false));
    assert_eq!(open_deck_name(app), "main.cir", "nothing opens yet");
    assert_eq!(
        said(app),
        (
            "Save changes to main.cir?".to_owned(),
            "Only one deck is open at a time, and other.cir takes its place. \
             Your changes to main.cir are lost if you don't save them."
                .to_owned()
        )
    );
    edited
}

#[test]
fn opening_another_deck_asks_and_save_then_opens_it() {
    let (mut app, folder) = setup();
    let edited = another_deck_asked_for(&mut app, &folder);

    let ctx = themed_context();
    click(&ctx, &mut app, "Save");
    frame(&ctx, &mut app, DESKTOP);

    assert_eq!(
        fs::read_to_string(folder.0.join("main.cir")).unwrap(),
        edited
    );
    assert_eq!(open_deck_name(&app), "other.cir");
    assert!(app.state.code.deck_choice.is_none());
}

#[test]
fn dont_save_opens_the_other_deck_and_leaves_the_first_file_as_it_was() {
    let (mut app, folder) = setup();
    another_deck_asked_for(&mut app, &folder);

    click(&themed_context(), &mut app, "Don't save");

    assert_eq!(open_deck_name(&app), "other.cir");
    assert!(app.state.code.deck_choice.is_none());
    assert_eq!(fs::read_to_string(folder.0.join("main.cir")).unwrap(), DECK);
}

#[test]
fn cancel_keeps_the_first_deck() {
    let (mut app, folder) = setup();
    let edited = another_deck_asked_for(&mut app, &folder);

    click(&themed_context(), &mut app, "Cancel");

    assert_eq!(open_deck_name(&app), "main.cir");
    assert!(deck(&app).root.dirty && deck(&app).root.text == edited);
    assert_eq!(fs::read_to_string(folder.0.join("main.cir")).unwrap(), DECK);
}

#[test]
fn dropping_a_deck_on_an_edited_one_asks() {
    let (mut app, folder) = setup();
    edit_deck(&mut app, &DECK.replace("1k", "2k"));
    let dropped = egui::DroppedFile {
        path: Some(folder.0.join("other.cir")),
        ..Default::default()
    };

    assert!(!app.state.open_dropped_deck(&[dropped], false));

    assert_eq!(open_deck_name(&app), "main.cir");
    assert_eq!(said(&app).0, "Save changes to main.cir?");
}

/// The navigator's row of another deck is no longer greyed while the open
/// deck holds edits: its press asks, and Don't save opens it.
#[test]
fn pressing_another_decks_row_asks() {
    let (mut app, _folder) = setup();
    edit_deck(&mut app, &DECK.replace("1k", "2k"));
    let ctx = themed_context();

    click(&ctx, &mut app, "other.cir");

    assert_eq!(open_deck_name(&app), "main.cir");
    assert_eq!(
        said(&app).1,
        "Only one deck is open at a time, and other.cir takes its place. \
         Your changes to main.cir are lost if you don't save them."
    );
    click(&ctx, &mut app, "Don't save");
    assert_eq!(open_deck_name(&app), "other.cir");
}

/// Open deck… stays available while the open deck holds edits, since it
/// asks about them before any file is asked for, and the question then
/// names no next deck.
#[test]
fn open_deck_stays_available_and_asks_without_naming_a_next_deck() {
    use rspice_app_code::workbench::documents::deck_files::discard::{AfterDeckChoice, DeckChoice};
    use rspice_app_workbench::workbench::framework::command_registry::ids;
    let (mut app, _folder) = setup();
    edit_deck(&mut app, &DECK.replace("1k", "2k"));

    assert!(app.command_key_enabled(ids::OPEN_NETLIST));
    let question =
        DeckChoice::replacing(&app.state.code.netlist, AfterDeckChoice::OpenDeckPicker).unwrap();
    assert_eq!(
        question
            .words(&app.state.code.netlist, app.state.workbench.messages())
            .1,
        "Only one deck is open at a time. \
         Your changes to main.cir are lost if you don't save them."
    );
}
