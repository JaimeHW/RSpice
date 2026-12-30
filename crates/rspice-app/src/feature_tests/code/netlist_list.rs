//! The Netlists list on the Netlist page's left panel, in whole
//! applications: the generated netlist and every deck the project lists,
//! each by its name, the decks of one name told apart by their folders, and
//! each row's state in what a screen reader is told.

#![cfg(not(target_arch = "wasm32"))]

use egui::accesskit::Role;

use super::netlist_workflow::{Folder, app_with_deck};
use crate::feature_tests::replay::{Control, Replay, only};
use crate::workbench::RSpiceApp;
use crate::workbench::examples::hierarchy_reference;
use rspice_app_code::workbench::documents::{deck_files, netlist_document};
use rspice_app_state::workbench::workspace::Workspace;

const DECK: &str = "* deck\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n";

/// `a.cir`, `one/main.cir` and `two/main.cir`, all in one project and open,
/// on the Netlist page with `two/main.cir` in front.
fn three_decks() -> (Folder, Replay) {
    let folder = Folder::new();
    let a = folder.write("a.cir", DECK);
    let one = folder.write("one/main.cir", DECK);
    let two = folder.write("two/main.cir", DECK);
    let mut app = app_with_deck(&a);
    assert!(
        app.state
            .save_project_to_path(&folder.0.join("decks.rspiceproj"))
    );
    assert!(app.state.open_deck_at(&one, false));
    assert!(app.state.open_deck_at(&two, false));
    assert_eq!(app.state.model.workspace.content.decks.len(), 3);
    app.state.workbench.activate(Workspace::Netlist);
    let mut replay = Replay::of(app);
    replay.frames(Vec::new());
    (folder, replay)
}

/// The list's rows as a screen reader is told them: every button named for
/// a netlist, in the order the panel lays them.
fn rows(controls: &[Control]) -> Vec<String> {
    controls
        .iter()
        .filter(|control| control.role == Role::Button)
        .map(|control| control.label.clone())
        // A deck's row is named for its file, which starts the name.
        .filter(|label| {
            label.starts_with("Generated netlist")
                || label
                    .find(".cir")
                    .is_some_and(|at| !label[..at].contains(' '))
        })
        .collect()
}

/// Every string a frame painted.
fn drawn(replay: &mut Replay) -> Vec<String> {
    fn collect(shape: &egui::epaint::Shape, text: &mut Vec<String>) {
        match shape {
            egui::epaint::Shape::Text(shape) => text.push(shape.galley.text().to_owned()),
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, text);
                }
            }
            _ => {}
        }
    }
    let output = replay.frame(Vec::new());
    let mut text = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut text);
    }
    text
}

#[test]
fn the_list_names_each_deck_by_its_file_and_two_of_one_name_by_their_folders() {
    let (_folder, mut replay) = three_decks();

    assert_eq!(
        rows(&replay.frames(Vec::new())),
        ["a.cir", "main.cir", "main.cir"]
    );
    let drawn = drawn(&mut replay);
    for folder in ["one", "two"] {
        assert!(drawn.iter().any(|text| text == folder), "{drawn:?}");
    }
    assert!(!drawn.iter().any(|text| text == "a"), "{drawn:?}");
    // Their tabs are told apart the same way.
    let tabs = rspice_app_workbench::workbench::chrome::document_bar::document_descriptors(
        &replay.app.state,
    )
    .into_iter()
    .map(|tab| tab.label)
    .filter(|label| label.ends_with(".cir") || label.contains(".cir \u{b7}"))
    .collect::<Vec<_>>();
    assert_eq!(
        tabs,
        ["a.cir", "main.cir \u{b7} one", "main.cir \u{b7} two"]
    );
}

/// The generated netlist's row follows what the project holds, never which
/// tabs are open: a deck project whose design is empty lists none, nor once
/// the deck's tab is closed; with no deck left in the project it is listed,
/// and its page says the design has nothing in it yet.
#[test]
fn the_generated_row_follows_what_the_project_holds_not_its_tabs() {
    let folder = Folder::new();
    let a = folder.write("a.cir", DECK);
    let mut app = app_with_deck(&a);
    app.state.workbench.activate(Workspace::Netlist);
    let mut replay = Replay::of(app);
    // The design's build answers that it has nothing to netlist.
    for _ in 0..10 {
        replay.frames(Vec::new());
    }
    assert_eq!(rows(&replay.frames(Vec::new())), ["a.cir"]);

    let id = open_deck(&replay, "a.cir");
    let state = &mut replay.app.state;
    deck_files::close_deck_tab(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        id,
    );
    let controls = replay.frames(Vec::new());
    assert_eq!(rows(&controls), ["a.cir"], "the deck's tab closed");
    assert!(replay.app.state.code.netlist.shows_nothing());

    let state = &mut replay.app.state;
    let messages = state.workbench.messages();
    deck_files::remove_deck(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        id,
        messages,
    )
    .expect("the deck is the project's");
    let controls = replay.frames(Vec::new());
    assert_eq!(rows(&controls), ["Generated netlist"], "no deck is left");
    let netlist = &replay.app.state.code.netlist;
    assert!(
        netlist.front == netlist_document::NetlistTab::Generated && !netlist.shows_nothing(),
        "and the generated netlist is in front"
    );
}

/// Decks of one name in folders of one name are told apart by the shortest
/// end of their folders' paths that differs.
#[test]
fn decks_in_folders_of_one_name_are_told_apart_by_the_end_of_their_paths() {
    let folder = Folder::new();
    let ax = folder.write("a/x/main.cir", DECK);
    let bx = folder.write("b/x/main.cir", DECK);
    let ay = folder.write("a/y/main.cir", DECK);
    let mut app = app_with_deck(&ax);
    assert!(app.state.open_deck_at(&bx, false));
    assert!(app.state.open_deck_at(&ay, false));
    let hints = deck_files::deck_folder_hints(&app.state.model)
        .into_iter()
        .map(|(_, hint)| hint)
        .collect::<Vec<_>>();
    let separator = std::path::MAIN_SEPARATOR;
    assert_eq!(
        hints,
        [
            format!("a{separator}x"),
            format!("b{separator}x"),
            "y".to_owned()
        ]
    );
}

/// The split between the list and the outline, dragged down, gives the
/// list more of the panel.
#[test]
fn the_split_between_the_list_and_the_outline_moves_when_dragged() {
    let (_folder, mut replay) = three_decks();
    let split = |controls: &[Control]| {
        controls
            .iter()
            .find(|control| control.label == "Split between the list and the outline")
            .map(|control| control.center)
            .expect("the split stands between the list and the outline")
    };
    let from = split(&replay.frames(Vec::new()));
    assert_eq!(replay.app.state.code.netlist.panel.list_share, None);
    let to = from + egui::vec2(0.0, 60.0);
    let button = |pressed| egui::Event::PointerButton {
        pos: if pressed { from } else { to },
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    replay.frames(vec![egui::Event::PointerMoved(from), button(true)]);
    replay.frames(vec![egui::Event::PointerMoved(to)]);
    replay.frames(vec![button(false)]);
    let moved = split(&replay.frames(Vec::new()));
    assert!(
        replay.app.state.code.netlist.panel.list_share.is_some(),
        "the drag moved the split"
    );
    assert!(moved.y > from.y + 30.0, "{from:?} -> {moved:?}");
}

/// Run names the deck it runs as the list's rows and the tabs do: by its
/// folder too, while another deck shares its name.
#[test]
fn run_names_a_deck_whose_name_another_deck_shares_by_its_folder() {
    use rspice_app_simulate::workbench::simulate::chrome::run_deck;
    let folder = Folder::new();
    let a = folder.write("a/main.cir", DECK);
    let b = folder.write("b/main.cir", DECK);
    let mut app = app_with_deck(&a);
    let named = |app: &RSpiceApp| {
        run_deck(
            Workspace::Netlist,
            &*app.state.code,
            &app.state.model,
            app.state.workbench.messages(),
        )
        .1
    };
    assert_eq!(named(&app).as_deref(), Some("main.cir"));
    assert!(app.state.open_deck_at(&b, false));
    assert_eq!(named(&app).as_deref(), Some("main.cir \u{b7} b"));
}

#[test]
fn a_row_says_its_deck_is_unsaved_or_not_found_and_a_press_brings_it_to_the_front() {
    let (folder, mut replay) = three_decks();
    let state = &mut replay.app.state;
    assert!(netlist_document::edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        format!("{DECK}* edited\n")
    ));
    std::fs::remove_file(folder.0.join("a.cir")).expect("a.cir is deleted");
    let state = &mut replay.app.state;
    deck_files::check_disk(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.disk_looks,
        state.workbench.messages(),
    );
    for _ in 0..200 {
        if state.code.disk_looks.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        let _ = deck_files::land_disk_looks(
            &mut state.model,
            &mut state.code.netlist,
            &mut state.code.disk_looks,
            state.workbench.messages(),
        );
    }

    let controls = replay.frames(Vec::new());
    assert_eq!(
        rows(&controls),
        ["a.cir, not found", "main.cir", "main.cir, unsaved"]
    );
    replay.click("main.cir", Role::Button);
    let front = replay.app.state.code.netlist.front_deck_id();
    let one = replay
        .app
        .state
        .code
        .netlist
        .decks
        .iter()
        .find(|deck| deck.root.path.ends_with("one/main.cir"))
        .map(|deck| deck.id);
    assert_eq!(front, one);
}

#[test]
fn the_generated_netlist_row_names_the_test_when_there_are_several_and_opens_its_tab() {
    let mut app = RSpiceApp::test_instance();
    app.state = hierarchy_reference::build().state;
    app.state.workbench.activate(Workspace::Netlist);
    let mut replay = Replay::of(app);
    assert_eq!(rows(&replay.frames(Vec::new())), ["Generated netlist"]);

    replay
        .app
        .state
        .model
        .sim_setup
        .create_plan("Second test")
        .expect("a second test");
    let test = replay
        .app
        .state
        .model
        .sim_setup
        .active_plan_name()
        .as_str()
        .to_owned();
    // The new test's netlist is refused, so the page keeps the last build
    // and the row says so after the test's name, as its tab does.
    let named = rows(&replay.frames(Vec::new()));
    let [row] = &named[..] else {
        panic!("one row for the generated netlist: {named:?}");
    };
    assert!(
        row.starts_with(&format!("Generated netlist · {test}")),
        "{row}"
    );
    let row = row.clone();

    let state = &mut replay.app.state;
    rspice_app_code::workbench::chrome::document_bar::code::close_netlist_generated(
        &mut state.code.netlist,
    );
    replay.frames(Vec::new());
    assert!(replay.app.state.code.netlist.shows_nothing());
    replay.click(&row, Role::Button);
    assert!(!replay.app.state.code.netlist.shows_nothing());
    assert_eq!(
        replay.app.state.code.netlist.front,
        netlist_document::NetlistTab::Generated
    );
}

#[test]
fn the_list_and_the_outline_close_to_their_headers_and_the_session_keeps_them() {
    let (_folder, mut replay) = three_decks();
    replay.click("Netlists", Role::Heading);
    assert!(replay.app.state.code.netlist.panel.list_closed);
    assert_eq!(rows(&replay.frames(Vec::new())), Vec::<String>::new());
    replay.click("main.cir", Role::Heading);
    assert!(replay.app.state.code.netlist.panel.outline_closed);

    let state = &replay.app.state;
    let session = rspice_app_code::workbench::documents::netlist_document::NetlistSession::of(
        &state.code.netlist,
        &state.code.netlist_open_documents,
        None,
    );
    let mut restored = replay.app.state.code.clone();
    restored.netlist.panel = Default::default();
    restored.restore_netlist_session(session);
    assert_eq!(restored.netlist.panel, replay.app.state.code.netlist.panel);

    replay.click("Netlists", Role::Heading);
    assert_eq!(
        rows(&replay.frames(Vec::new())),
        ["a.cir", "main.cir", "main.cir"]
    );
}

/// The deck named `label` in the list, its row's menu opened and `item`
/// pressed on it.
fn choose_on_row(replay: &mut Replay, label: &str, item: &str) {
    let at = only(&replay.frames(Vec::new()), label, Role::Button).center;
    replay.press_with(at, egui::PointerButton::Secondary, egui::Modifiers::NONE);
    replay.click(item, Role::Button);
}

/// The id of the open deck whose file's path ends in `tail`.
fn open_deck(replay: &Replay, tail: &str) -> rspice_app_state::state::DeckId {
    replay
        .app
        .state
        .code
        .netlist
        .decks
        .iter()
        .find(|deck| deck.root.path.ends_with(tail))
        .unwrap_or_else(|| panic!("{tail} is open"))
        .id
}

#[test]
fn a_deck_is_renamed_on_disk_from_its_row_and_its_edits_follow_it_unsaved() {
    let (folder, mut replay) = three_decks();
    folder.write("taken.cir", DECK);

    choose_on_row(&mut replay, "a.cir", "Rename");
    replay.type_text("cancelled");
    assert!(
        folder.0.join("a.cir").exists(),
        "name changed before Escape"
    );
    assert!(!folder.0.join("cancelled.cir").exists());
    replay.key(egui::Key::Escape, egui::Modifiers::NONE);
    assert!(folder.0.join("a.cir").exists());
    assert!(!folder.0.join("cancelled.cir").exists());
    // Only the name before the dot is selected, so the deck stays a `.cir`.
    choose_on_row(&mut replay, "a.cir", "Rename");
    replay.type_text("b\n");
    assert!(!folder.0.join("a.cir").exists());
    assert_eq!(
        std::fs::read_to_string(folder.0.join("b.cir")).unwrap(),
        DECK
    );
    assert_eq!(
        rows(&replay.frames(Vec::new())),
        ["b.cir", "main.cir", "main.cir"]
    );

    let two = open_deck(&replay, "two/main.cir");
    let state = &mut replay.app.state;
    let messages = state.workbench.messages();
    assert!(netlist_document::edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        format!("{DECK}* edited\n")
    ));
    assert_eq!(
        deck_files::rename_deck(
            &mut state.model,
            &mut state.code.netlist,
            two,
            "kept.cir",
            messages
        ),
        Ok(Some("Renamed main.cir to kept.cir.".to_owned()))
    );
    assert!(state.code.netlist.decks.unsaved(two).is_some());
    assert_eq!(
        std::fs::read_to_string(folder.0.join("two/kept.cir")).unwrap(),
        DECK
    );

    let b = open_deck(&replay, "b.cir");
    let state = &mut replay.app.state;
    assert_eq!(
        deck_files::rename_deck(
            &mut state.model,
            &mut state.code.netlist,
            b,
            "taken.cir",
            messages
        ),
        Err("A file named taken.cir is already in that folder.".to_owned())
    );
    assert!(folder.0.join("b.cir").exists());

    // The original file can move away before a rename. Its replacement
    // path must not become the place the pending edit is saved.
    let path = folder.0.join("two/kept.cir");
    let moved = folder.0.join("two/elsewhere.cir");
    std::fs::rename(&path, &moved).unwrap();
    assert!(
        deck_files::rename_deck(
            &mut state.model,
            &mut state.code.netlist,
            two,
            "failed.cir",
            messages
        )
        .is_err()
    );
    let root = &state.code.netlist.decks.get(two).unwrap().root;
    assert_eq!(root.path, path);
    assert!(root.dirty);
    let metadata = state
        .model
        .workspace
        .content
        .decks
        .iter()
        .find(|d| d.id == two)
        .unwrap();
    assert_eq!(metadata.name(), "kept.cir");
    assert_eq!(std::fs::read_to_string(moved).unwrap(), DECK);
    assert!(!folder.0.join("two/failed.cir").exists());
}

/// An open deck renamed, its case alone among the renames, saves its next
/// edit under the new name: the save does not take the renamed file for one
/// changed on disk.
#[test]
fn a_renamed_deck_saves_its_next_edit_under_the_new_name() {
    use rspice_app_project::workbench::project::commands::ProjectCommand;

    let folder = Folder::new();
    let a = folder.write("a.cir", DECK);
    let mut app = app_with_deck(&a);
    assert!(
        app.state
            .save_project_to_path(&folder.0.join("decks.rspiceproj"))
    );
    app.state.workbench.activate(Workspace::Netlist);
    let id = app
        .state
        .code
        .netlist
        .decks
        .first()
        .expect("a.cir is open")
        .id;
    for (name, edit) in [("b.cir", "* first\n"), ("B.cir", "* second\n")] {
        let state = &mut app.state;
        let messages = state.workbench.messages();
        deck_files::rename_deck(
            &mut state.model,
            &mut state.code.netlist,
            id,
            name,
            messages,
        )
        .unwrap_or_else(|why| panic!("{name}: {why}"));
        let text = format!("{DECK}{edit}");
        assert!(netlist_document::edit_deck_file(
            &mut state.model,
            &mut state.code.netlist,
            text.clone()
        ));

        app.execute_command_key(ProjectCommand::Save.key());

        let notices = super::notices_said(&mut app);
        assert!(
            !notices
                .iter()
                .any(|(title, _)| title.ends_with("not saved")),
            "{name}: the save does not fail: {notices:?}"
        );
        assert!(
            app.state.code.netlist.decks.unsaved(id).is_none(),
            "{name}: the deck holds no unsaved edits"
        );
        assert_eq!(
            std::fs::read_to_string(folder.0.join(name)).unwrap(),
            text,
            "{name}"
        );
        let root = &app.state.code.netlist.decks.get(id).unwrap().root;
        assert_eq!(root.name(), name);
        let project = folder.0.join("decks.rspiceproj");
        assert!(app.state.save_project_to_path(&project));
        let saved = rspice_app_services::io::load_project_file(&project).unwrap();
        let [deck] = &saved.file.workspace.decks[..] else {
            panic!("one deck")
        };
        assert_eq!((deck.id, deck.name()), (id, name.to_owned()));
        assert_eq!(deck.file_path(Some(&folder.0)), Some(folder.0.join(name)));
    }
}

#[test]
fn removing_a_deck_asks_first_about_unsaved_edits_and_never_deletes_its_file() {
    let (folder, mut replay) = three_decks();
    let state = &mut replay.app.state;
    assert!(netlist_document::edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        format!("{DECK}* edited\n")
    ));

    choose_on_row(
        &mut replay,
        "main.cir, unsaved",
        "Remove from project\u{2026}",
    );
    assert_eq!(replay.app.state.model.workspace.content.decks.len(), 3);
    replay.click("Don't save", Role::Button);
    assert_eq!(replay.app.state.model.workspace.content.decks.len(), 2);
    assert_eq!(
        std::fs::read_to_string(folder.0.join("two/main.cir")).unwrap(),
        DECK
    );

    choose_on_row(&mut replay, "a.cir", "Remove from project");
    assert_eq!(replay.app.state.model.workspace.content.decks.len(), 1);
    assert!(folder.0.join("a.cir").exists());
    assert_eq!(rows(&replay.frames(Vec::new())), ["main.cir"]);
}

#[test]
fn removing_a_deck_stops_on_cancel_or_a_failed_save() {
    let (folder, mut replay) = three_decks();
    let path = folder.0.join("two/main.cir");
    let id = open_deck(&replay, "two/main.cir");
    let edited = format!("{DECK}* edited\n");
    let state = &mut replay.app.state;
    assert!(netlist_document::edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        edited.clone()
    ));
    for answer in ["Cancel", "Save"] {
        choose_on_row(
            &mut replay,
            "main.cir, unsaved",
            "Remove from project\u{2026}",
        );
        let before = std::fs::metadata(&path).unwrap().permissions();
        let mut read_only = before.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&path, read_only).unwrap();
        replay.click(answer, Role::Button);
        std::fs::set_permissions(&path, before).unwrap();
        let state = &replay.app.state;
        assert!(state.code.deck_choice.is_none());
        assert_eq!(state.model.workspace.content.decks.len(), 3);
        let deck = &state.code.netlist.decks.get(id).unwrap().root;
        assert!(deck.dirty);
        assert_eq!(deck.text.as_str(), edited);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DECK);
    }
    assert!(
        super::notices_said(&mut replay.app)
            .iter()
            .any(|(title, _)| title == "File not saved")
    );
}

#[test]
fn removing_a_project_stored_deck_keeps_another_decks_edits() {
    let mut replay = Replay::new();
    for _ in 0..2 {
        assert!(replay.app.state.new_stored_deck());
    }
    let state = &mut replay.app.state;
    assert!(netlist_document::edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        DECK.to_owned()
    ));
    choose_on_row(&mut replay, "deck1.cir", "Remove from project");
    let state = &mut replay.app.state;
    let [remaining] = &state.model.workspace.content.decks[..] else {
        panic!("one deck")
    };
    assert_eq!(remaining.name(), "deck2.cir");
    assert_eq!(remaining.stored_deck().unwrap().text.as_str(), DECK);
    assert!(state.model.workspace.content.decks_dirty);
    assert!(state.code.deck_choice.is_none());
}

#[test]
fn the_page_reopens_every_decks_tab_and_its_includes_with_the_project() {
    use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;
    let folder = Folder::new();
    folder.write("models.inc", ".model dmod d\n");
    let a = folder.write(
        "a.cir",
        "* a\n.include models.inc\nV1 in 0 1\nD1 in 0 dmod\n.op\n.end\n",
    );
    let b = folder.write("b.cir", DECK);
    let mut app = app_with_deck(&a);
    assert!(app.state.open_deck_at(&b, false));
    // The project lists both decks as it is saved.
    assert!(
        app.state
            .save_project_to_path(&folder.0.join("decks.rspiceproj"))
    );
    app.state.workbench.activate(Workspace::Netlist);
    let names = |app: &RSpiceApp| {
        app.state
            .code
            .netlist
            .decks
            .iter()
            .map(|deck| deck.root.name())
            .collect::<Vec<_>>()
    };
    let includes = |app: &RSpiceApp| {
        let mut open = app
            .state
            .code
            .netlist_open_documents
            .iter()
            .filter(|document| matches!(document, WorkspaceDocumentId::NetlistDependency { .. }))
            .cloned()
            .collect::<Vec<_>>();
        open.sort_by_key(|document| format!("{document:?}"));
        open
    };
    let state = &mut app.state;
    let ids = state
        .code
        .netlist
        .decks
        .iter()
        .map(|deck| deck.id)
        .collect::<Vec<_>>();
    let [first, second] = ids[..] else {
        panic!("two decks are open: {ids:?}");
    };
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        first,
        &folder.0.join("models.inc"),
        state.workbench.messages(),
    )
    .expect("the include opens");
    assert!(deck_files::show_deck(
        &mut state.model,
        &mut state.code.netlist,
        second
    ));
    assert_eq!(names(&app), ["a.cir", "b.cir"]);
    let left = includes(&app);
    assert_eq!(left.len(), 1);

    let mut reopened = super::netlist_session::relaunch(&mut app);
    let ctx = crate::workbench::app::veriloga_design_tests::themed_context();
    for _ in 0..100 {
        if names(&reopened).len() == 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        crate::workbench::app::veriloga_design_tests::frame(
            &ctx,
            &mut reopened,
            crate::workbench::app::veriloga_design_tests::DESKTOP,
        );
    }
    assert_eq!(names(&reopened), ["a.cir", "b.cir"]);
    assert_eq!(includes(&reopened), left);
    assert_eq!(
        reopened.state.code.netlist.front,
        netlist_document::NetlistTab::Deck(second)
    );
}

#[test]
fn the_included_by_list_is_read_only_and_the_deck_navigator_selects_the_run_context() {
    let folder = Folder::new();
    folder.write("models.inc", ".model dmod d\n");
    let deck = |name: &str| {
        folder.write(
            name,
            format!("* {name}\n.include models.inc\nV1 in 0 1\nD1 in 0 dmod\n.op\n.end\n"),
        )
    };
    let (a, b) = (deck("a.cir"), deck("b.cir"));
    let mut app = app_with_deck(&a);
    app.state.workbench.activate(Workspace::Netlist);
    let mut replay = Replay::of(app);
    // Each deck is checked in front, which finds the file it includes.
    super::deck_shared_include::checked(&mut replay.app);
    assert!(replay.app.state.open_deck_at(&b, false));
    super::deck_shared_include::checked(&mut replay.app);
    let (first, second) = (open_deck(&replay, "a.cir"), open_deck(&replay, "b.cir"));
    let state = &mut replay.app.state;
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        first,
        &folder.0.join("models.inc"),
        state.workbench.messages(),
    )
    .expect("the include opens");

    let controls = replay.frames(Vec::new());
    let reader = |name: &str| {
        controls
            .iter()
            .find(|row| row.value.ends_with(name))
            .unwrap()
    };
    assert_eq!(reader("a.cir").label, "Included by");
    let second_row = reader("b.cir");
    assert!(!matches!(
        second_row.role,
        Role::Button | Role::ListBoxOption | Role::ComboBox
    ));
    replay.press_at(second_row.center);
    assert_eq!(replay.app.state.code.netlist.front_deck_id(), Some(first));
    replay.click("b.cir", Role::Button);
    super::deck_shared_include::activate_models_tab(&mut replay.app, first);
    assert!(matches!(
        &replay.app.state.code.netlist.front,
        netlist_document::NetlistTab::Include { deck: Some(deck), .. } if *deck == second
    ));
}

/// The name of the control that holds the keyboard.
fn focused(replay: &mut Replay) -> String {
    let tree = replay
        .frame(Vec::new())
        .platform_output
        .accesskit_update
        .expect("a frame with AccessKit on publishes its tree");
    tree.nodes
        .iter()
        .find(|(id, _)| *id == tree.focus)
        .and_then(|(_, node)| node.label())
        .unwrap_or_default()
        .to_owned()
}

/// The outline and the list answer the keys the Design rails do, over the
/// rows out of view too: Down from the filter field goes into the rows, Up,
/// Down, Home and End move, Right and Left open and close a row and step to
/// the row it holds or is held by, and Enter goes to the row's line. The
/// divider moves by the arrows as it does by the pointer.
#[test]
fn the_keys_move_over_the_outline_and_the_list() {
    use egui::{Key, Modifiers};
    let folder = Folder::new();
    let resistors = (1..=300)
        .map(|at| format!("R{at} in 0 1k\n"))
        .collect::<String>();
    let deck = format!(
        "* keys\n.subckt buf a b\nRb a b 1k\n.ends\nV1 in 0 1\nX1 in 0 buf\n{resistors}.op\n.end\n"
    );
    let a = folder.write("a.cir", &deck);
    let b = folder.write("b.cir", DECK);
    let mut app = app_with_deck(&b);
    assert!(app.state.open_deck_at(&a, false));
    app.state.workbench.activate(Workspace::Netlist);
    let mut replay = Replay::of(app);
    for _ in 0..4 {
        replay.frames(Vec::new());
    }
    let press = |replay: &mut Replay, keys: &[Key]| {
        for key in keys {
            replay.key(*key, Modifiers::NONE);
        }
        focused(replay)
    };
    replay
        .app
        .state
        .workbench
        .outbox
        .push(rspice_app_workbench::workbench::framework::requests::FocusNavigatorSearch);
    replay.frames(Vec::new());
    let first = press(&mut replay, &[Key::ArrowDown]);
    let mut walked = vec![first.clone()];
    while walked.last().is_some_and(|row| row != "X1") {
        assert!(walked.len() < 12, "{walked:?}");
        walked.push(press(&mut replay, &[Key::ArrowDown]));
    }
    assert!(walked.iter().any(|row| row == "Instances"), "{walked:?}");

    // X1 opens to what its subcircuit writes, and closes.
    assert_eq!(press(&mut replay, &[Key::ArrowRight]), "X1");
    assert_eq!(press(&mut replay, &[Key::ArrowRight]), "Rb");
    assert_eq!(press(&mut replay, &[Key::ArrowLeft]), "X1");
    assert_eq!(press(&mut replay, &[Key::ArrowLeft]), "X1");
    assert_eq!(press(&mut replay, &[Key::ArrowDown]), "R1");

    // To the end, past three hundred rows, and back to the group's heading.
    let last = press(&mut replay, &[Key::End]);
    assert_ne!(last, "R1");
    assert_eq!(press(&mut replay, &[Key::Home]), first);
    for _ in 0..walked.len() {
        replay.key(Key::ArrowDown, Modifiers::NONE);
    }
    assert_eq!(focused(&mut replay), "R1");
    for _ in 0..40 {
        replay.key(Key::ArrowDown, Modifiers::NONE);
    }
    assert_eq!(focused(&mut replay), "R41");
    assert_eq!(press(&mut replay, &[Key::ArrowLeft]), "Instances");

    // Enter goes to the row's line.
    press(&mut replay, &[Key::ArrowDown, Key::ArrowDown, Key::Enter]);
    assert_eq!(replay.app.state.code.netlist.cursor_line, 5);

    // The divider: Down gives the list a row more, Home its first height.
    let split = "Split between the list and the outline";
    let at = only(&replay.frames(Vec::new()), split, Role::Splitter).center;
    replay.press_at(at);
    replay.app.state.code.netlist.panel.list_share = None;
    let before = only(&replay.frames(Vec::new()), split, Role::Splitter)
        .center
        .y;
    for _ in 0..200 {
        if focused(&mut replay) == split {
            break;
        }
        replay.key(Key::Tab, Modifiers::NONE);
    }
    assert_eq!(focused(&mut replay), split);
    press(&mut replay, &[Key::ArrowDown]);
    let moved = only(&replay.frames(Vec::new()), split, Role::Splitter)
        .center
        .y;
    assert!(moved > before + 10.0, "{before} {moved}");
    press(&mut replay, &[Key::Home]);
    let home = only(&replay.frames(Vec::new()), split, Role::Splitter)
        .center
        .y;
    assert!((home - before).abs() < 0.5, "{before} {home}");
}

/// A deck's run writes what it measured in its log, a failed measurement
/// with its reason, and the outline shows each value beside its measurement,
/// as what it was once the deck is edited.
#[test]
fn what_a_deck_run_measured_is_in_its_log_and_beside_each_measurement() {
    const MEASURED: &str = "* rc\nV1 in 0 PULSE(0 5 0 1n 1n 5u 10u)\nR1 in out 1k\nC1 out 0 1p\n\
                            .tran 10n 4u\n.meas tran vtop MAX V(out)\n\
                            .meas tran tnever WHEN V(out)=9\n.end\n";
    let folder = Folder::new();
    let path = folder.write("rc.cir", MEASURED);
    let run = rspice_app_runs::simulation::controller::test_execution::run_manual_batch_at(
        MEASURED,
        &path,
        rspice_results::run::SimulationRunLifecycle::Completed,
    );
    let table = run
        .log
        .lines()
        .iter()
        .map(|line| line.message.as_str())
        .find(|line| line.starts_with(&format!("Run {} measured:", run.id)))
        .expect("the log holds what the run measured");
    let lines = table.lines().skip(1).collect::<Vec<_>>();
    assert_eq!(lines[0], "  VTOP    5.000 V", "{table}");
    assert!(lines[1].starts_with("  TNEVER  failed: "), "{table}");
    assert!(
        run.log
            .lines()
            .last()
            .is_some_and(|line| line.message.contains(" completed in ")),
        "the summary stays last"
    );

    let mut app = app_with_deck(&path);
    app.state.workbench.activate(Workspace::Netlist);
    rspice_app_code::workbench::surfaces::netlist::fixtures::keep_deck_run(
        &app.state.code.netlist,
        &mut app.state.runs,
        run.id,
        MEASURED,
    );
    app.state.model.simulation.retained.runs.push(run);
    let mut replay = Replay::of(app);
    let painted = |replay: &mut Replay| {
        for _ in 0..4 {
            replay.frames(Vec::new());
        }
        super::netlist_document::painted_text(&replay.frame(Vec::new()))
    };
    let shown = painted(&mut replay);
    assert!(shown.lines().any(|text| text == "5.000 V"), "{shown}");
    assert!(shown.lines().any(|text| text == "failed"), "{shown}");

    let edited = MEASURED.replace("C1 out 0 1p", "C1 out 0 2p");
    let state = &mut replay.app.state;
    assert!(
        rspice_app_code::workbench::documents::netlist_document::edit_deck_file(
            &mut state.model,
            &mut state.code.netlist,
            edited
        )
    );
    let shown = painted(&mut replay);
    assert!(shown.lines().any(|text| text == "was 5.000 V"), "{shown}");
    assert!(shown.lines().any(|text| text == "had failed"), "{shown}");
}
