//! The Netlists list on the Netlist page's left panel, in whole
//! applications: the generated netlist and every deck the project lists,
//! each by its name, the decks of one name told apart by their folders, and
//! each row's state in what a screen reader is told.

#![cfg(not(target_arch = "wasm32"))]

use egui::accesskit::Role;

use super::netlist_workflow::{Folder, app_with_deck};
use crate::feature_tests::replay::{Control, Replay};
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
        .filter(|label| {
            label.starts_with("Generated netlist")
                || label.starts_with("a.cir")
                || label.starts_with("main.cir")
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
    let row = format!("Generated netlist · {test}");
    assert_eq!(rows(&replay.frames(Vec::new())), [row.clone()]);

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
