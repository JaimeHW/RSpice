//! The Netlist workspace a launch leaves is the one the next launch opens:
//! the same tabs, the same one in front, and each document as it was left,
//! read back through the store the application keeps its session in.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rspice_app_code::workbench::documents::netlist_document::{NetlistSession, NetlistTab};
use rspice_app_state::workbench::preferences::TogglePreference;
use rspice_app_state::workbench::workspace::Workspace;

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, frame_with, themed_context};
use crate::workbench::app_state::AppState;

#[derive(Default)]
struct MemoryStorage(HashMap<String, String>);

impl eframe::Storage for MemoryStorage {
    fn get_string(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }

    fn set_string(&mut self, key: &str, value: String) {
        self.0.insert(key.to_owned(), value);
    }

    fn remove_string(&mut self, key: &str) {
        self.0.remove(key);
    }

    fn flush(&mut self) {}
}

/// A deck long enough to scroll, beside the file it includes, in a folder
/// of its own: the deck's path and the include's.
fn deck_on_disk() -> (PathBuf, PathBuf) {
    let folder =
        std::env::temp_dir().join(format!("rspice_netlist_session_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("deck folder");
    let include = folder.join("models.inc");
    std::fs::write(&include, ".model nch nmos\n").expect("include written");
    let mut deck = String::from("long deck\n.include models.inc\nV1 n1 0 1\n");
    for n in 1..=200 {
        deck.push_str(&format!("R{n} n{n} n{} 1k\n", n + 1));
    }
    deck.push_str(".op\n.end\n");
    let path = folder.join("long.cir");
    std::fs::write(&path, &deck).expect("deck written");
    (path, include)
}

/// The application with the deck open in front on the Netlist workspace,
/// its include open on a tab beside it, the editor gone to line 140 and
/// from there to the "R14" of line 143 by searching for it, and word wrap on.
fn working_app(deck: &Path, include: &Path) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let source = std::fs::read_to_string(deck).expect("deck read");
    assert!(
        app.state
            .open_test_deck(source, Some(deck.to_path_buf()), "long.cir")
    );
    app.state.workbench.activate(Workspace::Netlist);
    app.state
        .model
        .preferences
        .set_toggle(TogglePreference::EditorWordWrap, true);
    let state = &mut app.state;
    let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
    rspice_app_code::workbench::documents::deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        deck_id,
        include,
        state.workbench.messages(),
    )
    .expect("the include opens");
    assert!(
        rspice_app_code::workbench::documents::deck_files::show_deck(
            &mut state.model,
            &mut state.code.netlist,
            deck_id
        )
    );
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    app.state.code.netlist.requested_line = Some(140);
    frame(&ctx, &mut app, DESKTOP);
    app.state.code.netlist.find.open = true;
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![egui::Event::Text("R14".to_owned())],
    );
    frame(&ctx, &mut app, DESKTOP);
    app
}

/// What the application keeps of its Netlist workspace.
fn netlist_session(state: &AppState) -> NetlistSession {
    state.code.netlist_session(
        state
            .model
            .netlist_artifacts
            .generated_document
            .as_ref()
            .map(|document| document.id()),
    )
}

/// Store the application's session, and launch again from it, drawn twice.
pub(super) fn relaunch(app: &mut RSpiceApp) -> RSpiceApp {
    relaunch_on(&themed_context(), app)
}

/// [`relaunch`], drawn in `ctx`.
fn relaunch_on(ctx: &egui::Context, app: &mut RSpiceApp) -> RSpiceApp {
    let mut storage = MemoryStorage::default();
    app.state.store_session(&mut storage);
    let mut restored = AppState::restore_eframe_session(&storage).expect("the session restores");
    restored.restore_active_schematic_from_workspace();
    crate::workbench::app_state::services_access::initialize_from_session(&mut restored);
    let mut reopened = RSpiceApp::test_instance();
    reopened.state = restored;
    frame(ctx, &mut reopened, DESKTOP);
    frame(ctx, &mut reopened, DESKTOP);
    reopened
}

#[test]
fn a_launch_reopens_the_netlist_workspace_as_the_last_one_left_it() {
    let (deck, include) = deck_on_disk();
    let mut app = working_app(&deck, &include);
    let left = netlist_session(&app.state);
    let deck_id = app
        .state
        .code
        .netlist
        .decks
        .first()
        .expect("the deck is open")
        .id;
    let front = NetlistTab::Deck(deck_id);
    assert_eq!(left.front(), Some(&front));
    let view = left.view(&front).expect("the deck's view is kept");
    assert!(view.caret().is_some_and(|caret| caret > 0), "{view:?}");
    assert!(view.scrolled_down() > 0.0, "{view:?}");
    assert_eq!(view.last_search(), "R14");

    let reopened = relaunch(&mut app);

    let state = &reopened.state;
    assert_eq!(state.workbench.workspace, Workspace::Netlist);
    assert_eq!(state.code.netlist.front, front);
    assert_eq!(state.code.netlist.cursor_line, 142);
    assert_eq!(
        state.code.netlist.decks.first().map(|deck| deck.id),
        Some(deck_id)
    );
    assert!(
        state.code.netlist_open_documents.iter().any(|document| matches!(
            document,
            rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId::NetlistDependency { logical_identity, .. }
                if Path::new(logical_identity) == include
        )),
        "the include's tab reopens"
    );
    assert!(
        state
            .model
            .preferences
            .toggle(TogglePreference::EditorWordWrap)
    );
    assert_eq!(
        netlist_session(state),
        left,
        "every tab, the one in front and the deck's caret, selection, scroll and search come back"
    );
}

/// A launch that reads its deck away from the frame, as the application
/// does, reopens the same workspace: the tabs over the deck wait for its
/// read and reopen on the frame it lands in.
#[test]
fn a_launch_reading_its_deck_away_from_the_frame_reopens_the_workspace_over_it() {
    let (deck, include) = deck_on_disk();
    let mut app = working_app(&deck, &include);
    let left = netlist_session(&app.state);
    rspice_app_code::workbench::documents::deck_files::read_decks_away_here();

    let ctx = themed_context();
    let mut reopened = relaunch_on(&ctx, &mut app);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while reopened.state.code.netlist.decks.is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the deck never opened"
        );
        frame(&ctx, &mut reopened, DESKTOP);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    for _ in 0..3 {
        frame(&ctx, &mut reopened, DESKTOP);
    }

    let state = &reopened.state;
    assert_eq!(state.code.netlist.cursor_line, 142);
    assert_eq!(
        netlist_session(state),
        left,
        "every tab, the one in front and the deck's view come back"
    );
}

#[test]
fn a_deck_whose_file_went_between_launches_reopens_as_missing() {
    let (deck, include) = deck_on_disk();
    let mut app = working_app(&deck, &include);
    std::fs::remove_file(&deck).expect("the deck's file goes");

    let reopened = relaunch(&mut app);

    let missing = rspice_app_code::workbench::documents::deck_files::missing_deck(
        &reopened.state.model,
        &reopened.state.code.netlist,
    )
    .expect("the deck reopens as missing");
    assert_eq!(missing.path.file_name(), deck.file_name());
    assert_eq!(reopened.state.workbench.workspace, Workspace::Netlist);
}

/// What one frame told assistive technology: each node's label, whether it
/// is a toggled row or tab, whether it is disabled, and where it is.
fn told(output: &egui::FullOutput) -> Vec<(String, bool, bool, egui::Rect)> {
    output
        .platform_output
        .accesskit_update
        .iter()
        .flat_map(|update| update.nodes.iter())
        .filter_map(|(_, node)| {
            let bounds = node.bounds()?;
            Some((
                node.label()?.to_owned(),
                node.toggled().is_some(),
                node.is_disabled(),
                egui::Rect::from_min_max(
                    egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                    egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                ),
            ))
        })
        .collect()
}

/// The deck the launch reopens is missing: the workspace stands on its tab,
/// in its missing state alone. The deck's verbs are there and unavailable,
/// Run names the deck and cannot run it, nothing of the generated netlist's
/// view is shown, the outline is just the missing file's heading, and the
/// two ways out are offered once, in the page's body, where Remove asks
/// first.
#[test]
fn a_deck_whose_file_went_between_launches_stands_on_its_tab_in_its_missing_state() {
    let (deck, include) = deck_on_disk();
    let mut app = working_app(&deck, &include);
    let id = app
        .state
        .code
        .netlist
        .decks
        .first()
        .expect("the deck is open")
        .id;
    std::fs::remove_file(&deck).expect("the deck's file goes");

    let mut reopened = relaunch(&mut app);
    let ctx = themed_context();
    frame(&ctx, &mut reopened, DESKTOP);
    let output = frame(&ctx, &mut reopened, DESKTOP);

    assert_eq!(reopened.state.code.netlist.front, NetlistTab::Deck(id));
    let nodes = told(&output);
    let disabled = |wanted: &str| {
        nodes
            .iter()
            .find(|(label, ..)| label == wanted || label.starts_with(&format!("{wanted} (")))
            .map(|(_, _, disabled, _)| *disabled)
    };
    for verb in ["Save deck", "Export deck"] {
        assert_eq!(disabled(verb), Some(true), "{verb} is there, unavailable");
    }
    assert!(
        nodes
            .iter()
            .any(|(label, _, disabled, _)| label.starts_with("Run the deck long.cir") && *disabled),
        "Run names the missing deck and cannot run it: {nodes:?}"
    );
    // New deck and Open deck stay on the Netlists list's header.
    for gone in ["New deck from netlist", "Export netlist"] {
        assert_eq!(disabled(gone), None, "{gone} belongs to another view");
    }
    for way_out in ["Locate…", "Remove from project"] {
        let offered = nodes.iter().filter(|(label, ..)| label == way_out).count();
        assert_eq!(offered, 1, "{way_out} is offered once: {nodes:?}");
    }
    // Remove from project asks first, in the body: its row turns into the
    // question.
    let at = nodes
        .iter()
        .find(|(label, ..)| label == "Remove from project")
        .map(|(.., rect)| rect.center())
        .expect("Remove from project is offered");
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame_with(
        &ctx,
        &mut reopened,
        DESKTOP,
        vec![egui::Event::PointerMoved(at), button(true)],
    );
    frame_with(&ctx, &mut reopened, DESKTOP, vec![button(false)]);
    let output = frame(&ctx, &mut reopened, DESKTOP);
    let asking = told(&output);
    let offered = |wanted: &str| asking.iter().filter(|(label, ..)| label == wanted).count();
    // Words are published as a label node's value, controls by their label.
    let question = output
        .platform_output
        .accesskit_update
        .iter()
        .flat_map(|update| update.nodes.iter())
        .filter(|(_, node)| {
            node.role() == egui::accesskit::Role::Label
                && node.value() == Some("Remove long.cir from the project? The file stays on disk.")
        })
        .count();
    assert_eq!(
        [
            question,
            offered("Remove"),
            offered("Cancel"),
            offered("Locate…"),
            offered("Remove from project"),
        ],
        [1, 1, 1, 0, 0],
        "the body asks before it removes: {asking:?}"
    );
    // The left dock's column, right of the rail: the Netlists list names
    // the missing deck, and the outline under it is the missing file's
    // heading, with no rows.
    let in_outline = |(_, _, _, rect): &&(String, bool, bool, egui::Rect)| {
        rect.min.x > 50.0 && rect.max.x < 320.0
    };
    let rows = nodes
        .iter()
        .filter(in_outline)
        .filter(|(_, row, ..)| *row)
        .map(|(label, ..)| label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(rows, ["long.cir, not found"], "the outline has no rows");
    assert!(
        nodes
            .iter()
            .filter(in_outline)
            .any(|(label, ..)| label.starts_with("long.cir")),
        "the outline's heading names the missing file: {nodes:?}"
    );
}

/// `a.cir` and `b.cir` open in one project on the Netlist workspace, then
/// launched again with the first deck's read held, reading: the folder, the
/// reopened application, the hold, and each deck's id.
#[cfg(not(target_arch = "wasm32"))]
fn relaunched_while_the_first_deck_reads() -> (
    super::netlist_workflow::Folder,
    RSpiceApp,
    std::sync::mpsc::Sender<()>,
    rspice_app_state::state::DeckId,
    rspice_app_state::state::DeckId,
) {
    use rspice_app_code::workbench::documents::deck_files;

    let folder = super::netlist_workflow::Folder::new();
    let deck = "* deck\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n";
    let a = folder.write("a.cir", deck);
    let b = folder.write("b.cir", deck);
    let mut app = super::netlist_workflow::app_with_deck(&a);
    assert!(app.state.open_deck_at(&b, false));
    assert!(
        app.state
            .save_project_to_path(&folder.0.join("decks.rspiceproj"))
    );
    app.state.workbench.activate(Workspace::Netlist);
    let ids = app
        .state
        .code
        .netlist
        .decks
        .iter()
        .map(|deck| deck.id)
        .collect::<Vec<_>>();
    let [a, b] = ids[..] else {
        panic!("two decks are open: {ids:?}");
    };
    deck_files::read_decks_away_here();
    let held = deck_files::hold_next_deck_read();
    let reopened = relaunch(&mut app);
    assert!(
        reopened
            .state
            .code
            .netlist
            .reading_decks
            .iter()
            .any(|reading| reading.id == a),
        "a.cir is being read"
    );
    (folder, reopened, held, a, b)
}

/// Frames until the deck `last`, the launch's last, is open and no deck is
/// being read.
#[cfg(not(target_arch = "wasm32"))]
fn until_reopened(app: &mut RSpiceApp, last: rspice_app_state::state::DeckId) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let ctx = themed_context();
    loop {
        frame(&ctx, app, DESKTOP);
        let netlist = &app.state.code.netlist;
        if netlist.decks.contains(last) && netlist.reading_decks.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the decks never reopened"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    for _ in 0..3 {
        frame(&ctx, app, DESKTOP);
    }
}

/// A deck tab the reader closes while the launch reopens its decks stays
/// closed, and the decks after it still reopen.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_deck_tab_closed_while_the_launch_reopens_the_decks_stays_closed() {
    use rspice_app_code::workbench::documents::deck_files;

    let (_folder, mut app, held, a, b) = relaunched_while_the_first_deck_reads();
    let state = &mut app.state;
    deck_files::close_deck_tab(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        a,
    );
    drop(held);

    until_reopened(&mut app, b);

    let netlist = &app.state.code.netlist;
    assert!(!netlist.decks.contains(a), "a.cir stays closed");
    assert!(netlist.decks.contains(b), "b.cir reopens");
}

/// A deck the reader takes out of the project while the launch reopens its
/// decks is not reopened, and nothing says it is not in the project.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_deck_removed_while_the_launch_reopens_the_decks_is_not_reported() {
    use rspice_app_code::workbench::documents::deck_files;

    let (_folder, mut app, held, a, b) = relaunched_while_the_first_deck_reads();
    let state = &mut app.state;
    let messages = state.workbench.messages();
    deck_files::remove_deck(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        a,
        messages,
    )
    .expect("a.cir is removed");
    drop(held);

    until_reopened(&mut app, b);

    let netlist = &app.state.code.netlist;
    assert!(!netlist.decks.contains(a), "a.cir is not reopened");
    assert!(netlist.decks.contains(b), "b.cir reopens");
    let said: Vec<String> = app
        .state
        .model
        .log_buffer
        .entries()
        .map(|entry| entry.message.clone())
        .collect();
    assert!(
        !said
            .iter()
            .any(|line| line.contains("no longer in the project")),
        "nothing says a.cir is not in the project: {said:?}"
    );
}
