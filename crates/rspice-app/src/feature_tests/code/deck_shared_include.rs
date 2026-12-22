//! Two decks open at once that read the same include file: the file is
//! held once, so an edit made through one deck is what the other reads,
//! a save writes it once, and a step over it is taken back once.

#![cfg(not(target_arch = "wasm32"))]

use super::netlist_workflow::{Folder, app_with_deck};
use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
use rspice_app_code::workbench::documents::deck_files;
use rspice_app_code::workbench::documents::netlist_document::{
    NetlistTab, OwnedNetlistReplacement, edit_deck_file, open_diagnostic_location,
    replace_deck_files, undo_netlist_edit,
};
use rspice_app_project::workbench::project::commands::ProjectCommand;
use rspice_app_state::state::DeckId;
use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
use rspice_ui_kit::raster::HeadlessContext as _;
use std::fs;

const A: &str = "* a\n.lib models.inc tt\nV1 in 0 1\nR1 in a 1k\nD1 a 0 dmod\n.op\n.end\n";
const B: &str = "* b\n.lib models.inc tt\nV1 in 0 2\nR1 in a 2k\nD1 a 0 dmod\n.op\n.end\n";
const MODELS: &str = ".lib tt\n.model dmod d\n.endl tt\n";
const MORE: &str = ".lib tt\n.model dmod d\n.endl tt\n.lib ff\n.model dmod d is=1e-12\n.endl ff\n";

/// `a.cir` and `b.cir`, which both read `models.inc`, open at once, each
/// checked once; their ids.
fn two_decks() -> (Folder, RSpiceApp, DeckId, DeckId) {
    let folder = Folder::new();
    folder.write("models.inc", MODELS);
    let a = folder.write("a.cir", A);
    let b = folder.write("b.cir", B);
    let mut app = app_with_deck(&a);
    assert!(
        app.state
            .save_project_to_path(&folder.0.join("shared.rspiceproj"))
    );
    app.state.workbench.activate(Workspace::Netlist);
    checked(&mut app);
    assert!(app.state.open_deck_at(&b, false));
    checked(&mut app);
    let id = |name: &str| {
        app.state
            .code
            .netlist
            .decks
            .iter()
            .find(|deck| deck.root.name() == name)
            .unwrap_or_else(|| panic!("{name} is open"))
            .id
    };
    let (a, b) = (id("a.cir"), id("b.cir"));
    (folder, app, a, b)
}

/// Frames well after the last edit, so the file in front is checked as it
/// stands.
pub(super) fn checked(app: &mut RSpiceApp) {
    let ctx = themed_context();
    frame(&ctx, app, DESKTOP);
    for step in 0..20 {
        let time = 100.0 + f64::from(step) * 0.5;
        let _ = ctx.run_headless(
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
        let (revision, checked) = check_of_front(app);
        if checked == Some(revision) {
            return;
        }
    }
    panic!("deck check did not settle: {:?}", check_of_front(app));
}

/// `models.inc` brought to the front on its tab, as the deck `deck` reads
/// it.
fn show_models(app: &mut RSpiceApp, folder: &Folder, deck: DeckId) {
    show_include(app, &folder.0.join("models.inc"), deck);
}

fn show_include(app: &mut RSpiceApp, path: &std::path::Path, deck: DeckId) {
    let state = &mut app.state;
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        deck,
        path,
        state.workbench.messages(),
    )
    .expect("the include opens");
}

/// Activate the existing tab after choosing a deck in the navigator.
pub(super) fn activate_models_tab(app: &mut RSpiceApp, holder: DeckId) {
    let state = &mut app.state;
    let root = state.code.netlist.decks.get(holder).unwrap().tab_id();
    let key = state
        .code
        .netlist
        .decks
        .includes_of(holder)
        .next()
        .unwrap()
        .key();
    assert!(
        rspice_app_code::workbench::chrome::document_bar::code::activate_netlist_dependency(
            &mut state.model,
            &mut state.code.netlist,
            &mut state.code.netlist_open_documents,
            &mut state.runs,
            &root,
            &key,
            state.workbench.messages(),
        )
    );
}

/// The deck `deck` brought to the front.
fn show(app: &mut RSpiceApp, deck: DeckId) {
    let state = &mut app.state;
    assert!(deck_files::show_deck(
        &mut state.model,
        &mut state.code.netlist,
        deck
    ));
}

/// Every copy of `models.inc` the page holds, by its text.
fn models_held(app: &RSpiceApp, folder: &Folder) -> Vec<String> {
    let path = std::path::absolute(folder.0.join("models.inc")).unwrap();
    app.state
        .code
        .netlist
        .decks
        .all_files()
        .filter(|file| deck_files::same_file_path(&file.path, &path))
        .map(|file| file.text.as_str().to_owned())
        .collect()
}

/// The revision of the deck in front, and the one its check stands at.
fn check_of_front(app: &RSpiceApp) -> (u64, Option<u64>) {
    let sources = app.state.code.diagnostic_sources();
    let front = sources
        .netlist
        .first()
        .expect("the deck in front is listed");
    (front.revision, front.validated)
}

/// What the check of the file in front found, in its words.
fn findings(app: &RSpiceApp) -> Vec<String> {
    app.state
        .code
        .netlist
        .diagnostics
        .iter()
        .filter(|finding| finding.is_current())
        .map(|finding| finding.message.clone())
        .collect()
}

#[test]
fn an_include_edited_through_one_deck_is_what_the_other_decks_check_reads() {
    let (folder, mut app, a, b) = two_decks();
    assert_eq!(findings(&app), Vec::<String>::new());
    let renamed = MODELS.replace("dmod", "dfast");

    show_models(&mut app, &folder, a);
    let state = &mut app.state;
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        renamed.clone()
    ));
    show(&mut app, b);
    checked(&mut app);

    assert_eq!(findings(&app), ["Unknown model 'dmod' in this deck."]);
    assert_eq!(models_held(&app, &folder), [renamed]);
    assert_eq!(
        fs::read_to_string(folder.0.join("models.inc")).unwrap(),
        MODELS
    );
}

#[test]
fn a_shared_include_is_saved_once_and_neither_deck_finds_it_changed_on_disk() {
    let (folder, mut app, a, b) = two_decks();
    show_models(&mut app, &folder, a);
    let state = &mut app.state;
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        MORE.to_owned()
    ));
    show_models(&mut app, &folder, b);
    assert_eq!(models_held(&app, &folder), [MORE], "one copy, edited");

    app.execute_command_key(ProjectCommand::SaveAll.key());
    frame(&themed_context(), &mut app, DESKTOP);

    assert_eq!(
        fs::read_to_string(folder.0.join("models.inc")).unwrap(),
        MORE
    );
    let decks = &app.state.code.netlist.decks;
    for deck in [a, b] {
        assert!(decks.unsaved(deck).is_none(), "{deck:?}");
    }
    assert!(
        decks
            .all_files()
            .all(|file| !file.dirty && file.disk_change.is_none()),
        "nothing is unsaved or changed on disk"
    );
}

#[test]
fn a_step_over_a_shared_include_is_taken_back_once() {
    let (folder, mut app, a, b) = two_decks();
    show_models(&mut app, &folder, a);
    let key = app
        .state
        .code
        .netlist
        .decks
        .includes_of(a)
        .next()
        .expect("models.inc is open")
        .key();
    show(&mut app, a);
    let messages = app.state.workbench.messages();
    let state = &mut app.state;
    replace_deck_files(
        &mut state.model,
        &mut state.code.netlist,
        vec![
            OwnedNetlistReplacement::root(A, A.replace("dmod", "dfast"), 1),
            OwnedNetlistReplacement::dependency(key, MODELS, MODELS.replace("dmod", "dfast"), 1),
        ],
        messages,
    )
    .unwrap();
    assert_eq!(
        models_held(&app, &folder),
        [MODELS.replace("dmod", "dfast")]
    );

    show(&mut app, b);
    let state = &mut app.state;
    assert_eq!(
        undo_netlist_edit(&mut state.model, &mut state.code.netlist, messages),
        Ok(None),
        "b.cir's own file holds no step"
    );
    show(&mut app, a);
    let state = &mut app.state;
    assert!(
        undo_netlist_edit(&mut state.model, &mut state.code.netlist, messages)
            .unwrap()
            .is_some()
    );
    assert_eq!(models_held(&app, &folder), [MODELS]);
    let netlist = &app.state.code.netlist;
    assert_eq!(netlist.decks.get(a).unwrap().root.text.as_str(), A);
    let state = &mut app.state;
    assert_eq!(
        undo_netlist_edit(&mut state.model, &mut state.code.netlist, messages),
        Ok(None),
        "the step was taken back once, in both files"
    );
    frame(&themed_context(), &mut app, DESKTOP);
}

/// A deck behind the tab in front keeps its last check and builds nothing:
/// back in front with its files as they were, it stands at the revision its
/// check was made at, checked before any frame. A shared include edited
/// through the other deck since has it checked again.
#[test]
fn a_deck_back_in_front_keeps_its_last_check_unless_what_it_reads_changed() {
    let (folder, mut app, a, b) = two_decks();
    show(&mut app, a);
    checked(&mut app);
    let (checked_at, validated) = check_of_front(&app);
    assert_eq!(validated, Some(checked_at));

    show(&mut app, b);
    show(&mut app, a);
    assert_eq!(
        check_of_front(&app),
        (checked_at, Some(checked_at)),
        "no frame checked it"
    );

    show_models(&mut app, &folder, b);
    let state = &mut app.state;
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        MODELS.replace("dmod", "dfast")
    ));
    show(&mut app, a);
    let (revision, validated) = check_of_front(&app);
    assert_ne!(validated, Some(revision));
    checked(&mut app);
    assert_eq!(findings(&app), ["Unknown model 'dmod' in this deck."]);
}

/// The errors Problems counts for the page, as the status bar reads them.
fn counted(app: &RSpiceApp) -> (usize, usize) {
    let counts = listing(&app.state).counts();
    (counts.errors, counts.stale)
}

/// Problems lists the findings of every open deck, not only of the file in
/// front: the count stays as the front moves between the decks and an
/// include they read, a finding of a deck behind brings that deck to the
/// front, and a deck behind whose include was edited since keeps its
/// findings, stale.
#[test]
fn problems_lists_the_findings_of_every_open_deck() {
    let (folder, mut app, a, b) = two_decks();
    show_models(&mut app, &folder, b);
    let state = &mut app.state;
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        MODELS.replace("dmod", "dfast")
    ));
    show(&mut app, b);
    checked(&mut app);
    show(&mut app, a);
    checked(&mut app);
    assert_eq!(findings(&app), ["Unknown model 'dmod' in this deck."]);
    let in_a = app
        .state
        .code
        .netlist
        .diagnostics
        .iter()
        .find(|finding| finding.is_current())
        .expect("the finding in a.cir")
        .canonical
        .diagnostic_id;
    assert_eq!(counted(&app), (2, 0), "one error in each deck");
    show(&mut app, b);
    assert_eq!(counted(&app), (2, 0));
    show_models(&mut app, &folder, b);
    assert_eq!(counted(&app), (2, 0));

    let state = &mut app.state;
    open_diagnostic_location(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        &mut state.workbench,
        in_a,
    )
    .expect("the finding opens");
    assert_eq!(app.state.code.netlist.front, NetlistTab::Deck(a));

    show_models(&mut app, &folder, b);
    let state = &mut app.state;
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        MODELS.to_owned()
    ));
    show(&mut app, b);
    checked(&mut app);
    assert_eq!(counted(&app), (0, 1), "a.cir's finding stays, stale");
}

/// The include tabs the page lists, and whether the tab in front is one.
fn include_tabs(app: &RSpiceApp) -> (usize, bool) {
    let documents =
        rspice_app_code::workbench::chrome::document_bar::code::netlist_workspace_documents(
            app.state
                .code
                .netlist_tabs(&app.state.model, app.state.workbench.messages()),
        );
    let active = rspice_app_code::workbench::chrome::document_bar::code::active_netlist_document_id(
        &app.state.model,
        &app.state.code.netlist,
    );
    let includes = documents
        .iter()
        .filter(|document| matches!(document.id, WorkspaceDocumentId::NetlistDependency { .. }))
        .collect::<Vec<_>>();
    let in_front = includes
        .iter()
        .any(|document| Some(&document.id) == active.as_ref());
    (includes.len(), in_front)
}

/// An include two open decks read has one tab, read in the context of the
/// deck it was opened from: it stays the one tab, in front, as the reader
/// moves it to the other deck's context, and both decks are named as the
/// decks that read it.
#[test]
fn an_include_two_decks_read_has_one_tab_in_either_decks_context() {
    let (folder, mut app, a, b) = two_decks();
    show_models(&mut app, &folder, a);
    show_models(&mut app, &folder, b);
    assert_eq!(app.state.code.netlist.front_deck_id(), Some(b));
    assert_eq!(include_tabs(&app), (1, true));
    let key = app
        .state
        .code
        .netlist
        .front
        .include()
        .expect("the include is in front")
        .to_owned();
    let readers = deck_files::included_by(&app.state.code.netlist, b, &key)
        .into_iter()
        .map(|(_, name)| name)
        .collect::<Vec<_>>();
    assert_eq!(readers, ["a.cir", "b.cir"]);

    show(&mut app, a);
    activate_models_tab(&mut app, a);
    assert_eq!(app.state.code.netlist.front_deck_id(), Some(a));
    assert_eq!(include_tabs(&app), (1, true));
}

/// The check names an include by its canonical path. Opening it through
/// another spelling should connect it to the same readers, without also
/// picking up a different file of the same name.
#[test]
fn a_shared_include_opened_by_an_alias_keeps_its_readers() {
    let (folder, mut app, a, b) = two_decks();
    let other = folder.write("other/models.inc", MODELS);
    show_include(&mut app, &other, b);
    let netlist = &app.state.code.netlist;
    let key = netlist.front.include().expect("the other file is open");
    assert_eq!(netlist.decks.readers(b, key), [b]);

    let alias = folder.0.join("other").join("..").join("models.inc");
    show_include(&mut app, &alias, b);
    let netlist = &app.state.code.netlist;
    let key = netlist.front.include().expect("the shared file is open");
    assert_eq!(netlist.decks.readers(b, key), [a, b]);
    assert!(netlist.decks.read_elsewhere(b, key));
    assert_eq!(netlist.decks.read_by(a).count(), 1);
    assert_eq!(netlist.decks.unopened_includes(a).count(), 0);
}

/// The same pathname can lead to a different file between checking the
/// first deck and opening the include from the second.
#[cfg(unix)]
#[test]
fn an_include_replaced_by_a_link_does_not_inherit_the_previous_readers() {
    let (folder, mut app, _a, b) = two_decks();
    let path = fs::canonicalize(folder.0.join("models.inc")).expect("the checked file");
    let other = folder.write("other/models.inc", MODELS);
    fs::remove_file(&path).expect("remove the checked file");
    std::os::unix::fs::symlink(other, &path).expect("link to the other file");
    show_include(&mut app, &path, b);
    let netlist = &app.state.code.netlist;
    let key = netlist.front.include().expect("the replacement is open");
    assert_eq!(netlist.decks.readers(b, key), [b]);
}

/// What Run runs on the Netlist page, by the deck's name: `None` for the
/// test.
fn run_deck(app: &RSpiceApp) -> Option<String> {
    app.state
        .code
        .manual_deck()
        .map(|deck| deck.name.to_owned())
}

/// Run on the Netlist page runs the netlist in front: a deck's tab runs
/// that deck, and an include's tab runs the deck it is read for, which
/// moves with it.
#[test]
fn run_runs_the_netlist_in_front() {
    use rspice_app_runs::simulation::controller::test_execution::run_manual_deck_of;
    use rspice_app_state::state::SimulationRunIntent;

    let (folder, mut app, a, b) = two_decks();
    app.state.model.simulation.execution.run_intent = SimulationRunIntent::ManualDeck;
    let supply = |app: &RSpiceApp| run_manual_deck_of(&app.state).measurement("V(in)").unwrap();
    assert_eq!(run_deck(&app).as_deref(), Some("b.cir"));
    show(&mut app, a);
    assert_eq!(run_deck(&app).as_deref(), Some("a.cir"));
    show_models(&mut app, &folder, b);
    assert_eq!(run_deck(&app).as_deref(), Some("b.cir"));
    assert!((supply(&app) - 2.0).abs() < 1e-10);
    show(&mut app, a);
    activate_models_tab(&mut app, b);
    assert_eq!(run_deck(&app).as_deref(), Some("a.cir"));
    assert!((supply(&app) - 1.0).abs() < 1e-10);
}

/// Closing the tab that opened the file hands the editor to its other
/// reader. On reopening the first deck the edit and both contexts survive.
#[test]
fn an_unsaved_shared_include_survives_its_owning_deck_closing_and_reopening() {
    let (folder, mut app, a, b) = two_decks();
    show_models(&mut app, &folder, b);
    let state = &mut app.state;
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        MORE.to_owned()
    ));
    show(&mut app, a);
    activate_models_tab(&mut app, b);
    let state = &mut app.state;
    deck_files::close_deck_tab(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        b,
    );
    assert_eq!(models_held(&app, &folder), [MORE]);
    assert_eq!(include_tabs(&app), (1, true));
    let state = &mut app.state;
    deck_files::open_deck_by_id(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        b,
        state.workbench.messages(),
    )
    .expect("reopen b.cir");
    checked(&mut app);
    show_models(&mut app, &folder, a);
    let netlist = &app.state.code.netlist;
    let key = netlist.front.include().unwrap();
    assert_eq!(netlist.decks.holder(a, key), Some(a));
    assert_eq!(netlist.decks.readers(a, key), [a, b]);
    assert_eq!(models_held(&app, &folder), [MORE]);
    assert_eq!(
        fs::read_to_string(folder.0.join("models.inc")).unwrap(),
        MODELS
    );
}

#[test]
fn a_checked_deck_that_drops_the_shared_library_is_no_longer_a_reader() {
    for dropped_holder in [false, true] {
        let (folder, mut app, a, b) = two_decks();
        let holder = if dropped_holder { b } else { a };
        show_models(&mut app, &folder, holder);
        show(&mut app, b);
        let state = &mut app.state;
        assert!(edit_deck_file(
            &mut state.model,
            &mut state.code.netlist,
            B.replace(".lib models.inc tt", ".model dmod d")
        ));
        checked(&mut app);
        assert!(findings(&app).is_empty());
        activate_models_tab(&mut app, holder);
        assert_eq!(app.state.code.netlist.front_deck_id(), Some(a));
        let netlist = &app.state.code.netlist;
        let key = netlist.front.include().unwrap();
        assert_eq!(netlist.decks.readers(a, key), [a]);
        assert!(!netlist.decks.read_elsewhere(a, key));
    }
}

/// Save deck as… with copies of `a.cir`, while `models.inc`, which both
/// decks read, shows with `b.cir` holding unsaved edits, copies the edited
/// text; an edit in a file only `b.cir` reads does not hold it.
#[test]
fn save_as_with_copies_carries_a_shared_includes_unsaved_edits() {
    let folder = Folder::new();
    folder.write("models.inc", MODELS);
    folder.write("b_only.inc", "R9 in 0 9k\n");
    let a = folder.write("a.cir", A);
    let b = folder.write("b.cir", B.replacen(".op", ".include b_only.inc\n.op", 1));
    let mut app = app_with_deck(&a);
    assert!(
        app.state
            .save_project_to_path(&folder.0.join("shared.rspiceproj"))
    );
    app.state.workbench.activate(Workspace::Netlist);
    assert!(app.state.open_deck_at(&b, false));
    let id = |name: &str| {
        app.state
            .code
            .netlist
            .decks
            .iter()
            .find(|deck| deck.root.name() == name)
            .unwrap_or_else(|| panic!("{name} is open"))
            .id
    };
    let (a, b) = (id("a.cir"), id("b.cir"));
    show_models(&mut app, &folder, b);
    let state = &mut app.state;
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        MORE.to_owned()
    ));
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        b,
        &folder.0.join("b_only.inc"),
        state.workbench.messages(),
    )
    .expect("b_only.inc opens");
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        "R9 in 0 10k\n".to_owned()
    ));
    show(&mut app, a);
    let copy = folder.0.join("copy");
    fs::create_dir_all(&copy).expect("the folder");

    assert!(!app.state.save_deck_as_at(&copy.join("a.cir")));
    let asked = super::notices_said(&mut app);
    let form = app
        .state
        .code
        .save_as_form
        .as_mut()
        .unwrap_or_else(|| panic!("the form asks about the copies: {asked:?}"));
    form.copy = true;
    let saved = app.state.submit_deck_form();

    let notices = super::notices_said(&mut app);
    assert!(saved, "Save As saves: {notices:?}");
    assert_eq!(
        fs::read_to_string(copy.join("models.inc")).unwrap(),
        MORE,
        "the copy carries the unsaved edits"
    );
    assert_eq!(
        fs::read_to_string(folder.0.join("models.inc")).unwrap(),
        MODELS,
        "the file itself is as it was"
    );
}
