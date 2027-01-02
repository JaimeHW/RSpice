//! A deck's files against the disk. A file something else changed is read
//! again into a tab that holds no edits; a tab that holds edits keeps them,
//! shows the change and asks: Reload, Keep mine or Compare. Run saves the
//! deck's files first, so an edited include is what the run reads, and it
//! waits while a file changed under edits. A deck whose file is gone can be
//! found again, or taken out of the project, which leaves its file alone.

#![cfg(not(target_arch = "wasm32"))]

use super::netlist_document::painted_text;
use super::netlist_workflow::{Folder, app_with_deck, dispatched, opened};
use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
use crate::workbench::app_state::AppState;
use rspice_app_code::workbench::documents::deck_files;
use rspice_app_code::workbench::documents::netlist_document::edit_deck_file;
use rspice_app_code::workbench::documents::netlist_tabs::NetlistTab;
use rspice_app_state::state::ProjectDeck;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;

const DECK: &str = "* amp\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n";
const EDITED: &str = "* amp\nV1 in 0 1\nR1 in 0 2k\n.op\n.end\n";
const ON_DISK: &str = "* amp\nV1 in 0 1\nR1 in 0 10k\n.op\n.end\n";

/// The deck's own tab.
fn root(state: &AppState) -> &deck_files::OpenFile {
    &state
        .code
        .netlist
        .decks
        .first()
        .expect("a deck is open")
        .root
}

/// Show the Netlist page again, after a frame that showed another page.
fn show_the_page_again(ctx: &egui::Context, app: &mut RSpiceApp) -> egui::FullOutput {
    app.state.workbench.activate(Workspace::Design);
    frame(ctx, app, DESKTOP);
    app.state.workbench.activate(Workspace::Netlist);
    frame(ctx, app, DESKTOP)
}

/// The deck at `path`, open with `EDITED` in its tab, then rewritten on
/// disk by something else.
fn edited_then_changed_on_disk(path: &std::path::Path) -> AppState {
    let mut state = opened(path);
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        EDITED.to_owned()
    ));
    std::fs::write(path, ON_DISK).expect("another writer");
    assert_eq!(
        deck_files::check_disk(
            &mut state.model,
            &mut state.code.netlist,
            &mut state.code.disk_looks,
            state.workbench.messages()
        ),
        Vec::<String>::new()
    );
    state
}

/// A file changed on disk is read again into a tab with no edits when the
/// page is shown, and the status bar says so; a frame of the page already
/// in front does not look.
#[test]
fn a_file_changed_on_disk_is_read_again_into_a_clean_tab_when_the_page_shows() {
    let folder = Folder::new();
    let path = folder.write("amp.cir", DECK);
    let mut app = app_with_deck(&path);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    std::fs::write(&path, ON_DISK).expect("another writer");

    frame(&ctx, &mut app, DESKTOP);
    assert_eq!(app.state.model.simulation.source.netlist_content, DECK);

    show_the_page_again(&ctx, &mut app);

    assert_eq!(app.state.model.simulation.source.netlist_content, ON_DISK);
    assert_eq!(root(&app.state).text, ON_DISK);
    assert!(!root(&app.state).dirty);
    assert_eq!(
        app.state.prompt_text(),
        Some("Reloaded amp.cir: changed on disk.")
    );
    let outline = rspice_app_code::workbench::documents::netlist_document::visible_source_index_now(
        &app.state.model,
        &mut app.state.code.netlist,
    );
    assert!(
        outline.describes(ON_DISK),
        "the outline is the file's text as it now stands"
    );
}

/// A tab holding edits keeps them when its file changes on disk, and the
/// band over it says so and offers the three answers.
#[test]
fn a_tab_holding_edits_keeps_them_and_shows_the_change_on_disk() {
    let folder = Folder::new();
    let path = folder.write("amp.cir", DECK);
    let mut app = app_with_deck(&path);
    assert!(edit_deck_file(
        &mut app.state.model,
        &mut app.state.code.netlist,
        EDITED.to_owned()
    ));
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    std::fs::write(&path, ON_DISK).expect("another writer");

    show_the_page_again(&ctx, &mut app);
    let output = frame(&ctx, &mut app, DESKTOP);

    assert_eq!(app.state.model.simulation.source.netlist_content, EDITED);
    assert!(root(&app.state).dirty);
    let painted = painted_text(&output);
    for words in [
        "amp.cir changed on disk since you opened it.",
        "Reload",
        "Keep mine",
        "Compare",
    ] {
        assert!(painted.contains(words), "{words}: {painted}");
    }
}

/// Run waits while a file of the deck changed on disk under edits, and
/// writes nothing.
#[test]
fn run_waits_while_a_file_changed_on_disk_holds_edits() {
    let folder = Folder::new();
    let path = folder.write("amp.cir", DECK);
    let mut app = app_with_deck(&path);
    app.state.workbench.activate(Workspace::Netlist);
    assert!(edit_deck_file(
        &mut app.state.model,
        &mut app.state.code.netlist,
        EDITED.to_owned()
    ));
    std::fs::write(&path, ON_DISK).expect("another writer");

    app.execute_command_key(ids::RUN_SIMULATION);

    let state = &app.state;
    assert!(!state.model.simulation.execution.trigger_simulation);
    assert_eq!(
        state.prompt_text(),
        Some("Run is waiting: amp.cir changed on disk. Reload it, keep yours or compare the two.")
    );
    assert_eq!(std::fs::read_to_string(&path).expect("the deck"), ON_DISK);
    assert_eq!(root(state).text, EDITED);
    let painted = painted_text(&frame(&themed_context(), &mut app, DESKTOP));
    assert!(
        painted.contains("Waiting: amp.cir changed on disk"),
        "the run state says what it waits for: {painted}"
    );
}

/// Reload drops the tab's edits for the file on disk.
#[test]
fn reload_takes_the_file_on_disk_for_the_edits() {
    let folder = Folder::new();
    let path = folder.write("amp.cir", DECK);
    let mut state = edited_then_changed_on_disk(&path);

    deck_files::reload_from_disk(
        &mut state.model,
        &mut state.code.netlist,
        None,
        state.workbench.messages(),
    )
    .expect("reloaded");

    assert_eq!(state.model.simulation.source.netlist_content, ON_DISK);
    assert_eq!(root(&state).text, ON_DISK);
    assert!(!root(&state).dirty);
    assert!(root(&state).disk_change.is_none());
}

/// Keep mine keeps the edits, and the next Save writes them over the file.
#[test]
fn keep_mine_keeps_the_edits_and_save_writes_them_over_the_file() {
    let folder = Folder::new();
    let path = folder.write("amp.cir", DECK);
    let mut state = edited_then_changed_on_disk(&path);

    deck_files::keep_mine(&mut state.code.netlist, None);
    deck_files::save_shown_file(&mut state.code.netlist, state.workbench.messages())
        .expect("saved");

    assert_eq!(std::fs::read_to_string(&path).expect("the deck"), EDITED);
    assert!(!root(&state).dirty);
}

/// Compare shows the file on disk against the tab, and the tab keeps its
/// edits.
#[test]
fn compare_shows_the_file_on_disk_against_the_tab() {
    let folder = Folder::new();
    let path = folder.write("amp.cir", DECK);
    let mut state = edited_then_changed_on_disk(&path);

    deck_files::compare_with_disk(
        &mut state.model,
        &mut state.code.netlist,
        None,
        state.workbench.messages(),
    )
    .expect("compared");

    assert!(
        state.code.netlist.front.is_comparison(),
        "the comparison is in front"
    );
    let shown = &state.model.simulation.source.netlist_content;
    for line in [
        "--- amp.cir on disk",
        "+++ amp.cir in RSpice",
        "-R1 in 0 10k",
        "+R1 in 0 2k",
    ] {
        assert!(shown.contains(line), "{line}: {shown}");
    }
    assert_eq!(root(&state).text, EDITED);
    assert!(root(&state).dirty);
}

/// Comparing an include with its file on disk names the include on the
/// comparison's tab, not the deck that reads it.
#[test]
fn comparing_an_include_with_its_file_names_the_include_on_the_tab() {
    let folder = Folder::new();
    let include = folder.write("models.inc", ".model dmod d is=1e-14\n");
    let deck = folder.write(
        "inc.cir",
        "* include\n.include models.inc\nV1 in 0 1\nR1 in a 1k\nD1 a 0 dmod\n.op\n.end\n",
    );
    let mut app = app_with_deck(&deck);
    app.state.workbench.activate(Workspace::Netlist);
    let state = &mut app.state;
    let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        deck_id,
        &include,
        state.workbench.messages(),
    )
    .expect("the include opens");
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        ".model dmod d is=3e-14\n".to_owned()
    ));
    // Another length too: the clock of the disk may not have moved on.
    std::fs::write(&include, ".model dmod d is=5.0e-14\n").expect("another writer");
    let _ = deck_files::check_disk(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.disk_looks,
        state.workbench.messages(),
    );
    let key = state
        .code
        .netlist
        .front
        .include()
        .map(str::to_owned)
        .expect("the include is in front");

    deck_files::compare_with_disk(
        &mut state.model,
        &mut state.code.netlist,
        Some(&key),
        state.workbench.messages(),
    )
    .expect("compared");

    let labels =
        rspice_app_workbench::workbench::chrome::document_bar::document_descriptors(&app.state)
            .into_iter()
            .map(|tab| tab.label)
            .collect::<Vec<_>>();
    assert!(
        labels
            .iter()
            .any(|label| label.starts_with("models.inc on disk") && label.ends_with("models.inc")),
        "{labels:?}"
    );
}

/// An include edited on its tab is saved by Run, and the run reads the
/// edit (NL-10).
#[test]
fn run_saves_an_edited_include_and_the_run_reads_it() {
    let folder = Folder::new();
    let include = folder.write("models.inc", ".model dmod d is=1e-14\n");
    let deck = folder.write(
        "inc.cir",
        "* include\n.include models.inc\nV1 in 0 1\nR1 in a 1k\nD1 a 0 dmod\n.op\n.end\n",
    );
    let mut app = app_with_deck(&deck);
    app.state.workbench.activate(Workspace::Netlist);
    let state = &mut app.state;
    let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        deck_id,
        &include,
        state.workbench.messages(),
    )
    .expect("the include opens");
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        ".model dmod d is=3e-14\n".to_owned()
    ));
    let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
    assert!(deck_files::show_deck(
        &mut state.model,
        &mut state.code.netlist,
        deck_id
    ));

    app.execute_command_key(ids::RUN_SIMULATION);

    assert_eq!(
        std::fs::read_to_string(&include).expect("the include"),
        ".model dmod d is=3e-14\n"
    );
    let netlist = dispatched(&mut app.state).expect("the deck runs");
    assert!(netlist.contains("3e-14"), "{netlist}");
}

/// A run refused on a card an include wrote brings the include to the front
/// on its tab, the caret on that card's line, and the notice names the deck,
/// then the include and its own line, and the parser's words.
#[test]
fn a_run_refused_by_a_card_in_an_include_opens_the_include_at_that_line() {
    let folder = Folder::new();
    folder.write(
        "models.inc",
        "* models\n.model dmod d is=1e-14\nR9 a 0 {1k\n",
    );
    let deck = folder.write(
        "inc.cir",
        "* include\n.include models.inc\nV1 in 0 1\nR1 in a 1k\nD1 a 0 dmod\n.op\n.end\n",
    );
    let mut app = app_with_deck(&deck);
    app.state.workbench.activate(Workspace::Netlist);

    app.execute_command_key(ids::RUN_SIMULATION);

    assert_eq!(
        super::notices_said(&mut app),
        [(
            "Deck did not run".to_owned(),
            "inc.cir: models.inc, line 3: Unterminated expression".to_owned()
        )]
    );
    let netlist = &app.state.code.netlist;
    assert!(
        netlist
            .front
            .include()
            .is_some_and(|include| include.ends_with("models.inc")),
        "{:?}",
        netlist.front
    );
    assert_eq!(netlist.requested_line, Some(3));
}

/// A deck whose file is not where the project says is named with where it
/// was looked for, and Locate reads it from where it is now.
#[test]
fn a_deck_whose_file_is_gone_is_found_again_with_locate() {
    let folder = Folder::new();
    let moved = folder.write("found/amp.cir", DECK);
    let gone = folder.0.join("amp.cir");
    let mut state = AppState::default();
    state
        .model
        .workspace
        .content
        .decks
        .push(ProjectDeck::for_file(&gone, None));
    let id = state.model.workspace.content.decks[0].id;
    deck_files::open_project_deck(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        state.workbench.messages(),
    );
    let missing =
        deck_files::missing_deck(&state.model, &state.code.netlist).expect("the deck is missing");
    assert_eq!((missing.id, missing.name.as_str()), (id, "amp.cir"));
    assert_eq!(missing.path, gone);

    deck_files::locate_deck(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        id,
        &moved,
        state.workbench.messages(),
    )
    .expect("located");

    assert_eq!(state.model.simulation.source.netlist_content, DECK);
    assert_eq!(
        state.model.workspace.content.decks[0].file_path(None),
        Some(moved)
    );
    assert!(deck_files::missing_deck(&state.model, &state.code.netlist).is_none());
}

/// Simulate says that the deck it would list is missing, with the ways out
/// the Netlist page offers, and not that the deck states no analysis.
#[test]
fn simulate_says_that_its_deck_is_missing() {
    let folder = Folder::new();
    let path = folder.write("amp.cir", DECK);
    let mut app = RSpiceApp::test_instance();
    app.state
        .model
        .workspace
        .content
        .decks
        .push(ProjectDeck::for_file(&path, None));
    std::fs::remove_file(&path).expect("the deck goes");
    app.state.workbench.activate(Workspace::Simulate);
    assert!(app.state.model.runs_its_deck());

    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    let painted = painted_text(&frame(&ctx, &mut app, DESKTOP));
    for words in ["amp.cir is missing", "Locate"] {
        assert!(painted.contains(words), "{words}: {painted}");
    }
    assert!(!painted.contains("states no analysis"), "{painted}");
}

/// Remove from project takes the deck out of the project and closes it;
/// its file stays as it was. A deck holding edits is not removed.
#[test]
fn remove_from_project_leaves_the_file() {
    let folder = Folder::new();
    let path = folder.write("amp.cir", DECK);
    let mut state = opened(&path);
    let id = state.model.workspace.content.decks[0].id;
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        EDITED.to_owned()
    ));
    assert_eq!(
        deck_files::remove_deck(
            &mut state.model,
            &mut state.code.netlist,
            &mut state.code.netlist_open_documents,
            &mut state.runs,
            id,
            state.workbench.messages(),
        ),
        Err("Save amp.cir before removing amp.cir from the project.".to_owned())
    );
    deck_files::save_shown_file(&mut state.code.netlist, state.workbench.messages())
        .expect("saved");

    let removed = deck_files::remove_deck(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        id,
        state.workbench.messages(),
    );

    assert_eq!(removed, Ok("amp.cir".to_owned()));
    assert_eq!(std::fs::read_to_string(&path).expect("the deck"), EDITED);
    assert!(state.model.workspace.content.decks.is_empty());
    assert!(state.code.netlist.decks.is_empty());
}

/// A library two lines name for two sections is what the check read for
/// each line, two rows of the Includes list; opening it from either is one
/// tab (NL-3).
#[test]
fn a_library_named_twice_is_two_lines_of_the_check_and_one_tab() {
    let folder = Folder::new();
    let library = folder.write(
        "m.lib",
        "* corners\n.lib tt\n.model dmod d is=1e-14\n.endl tt\n\
         .lib res\n.model dbig d is=1e-12\n.endl res\n",
    );
    let deck = folder.write(
        "two.cir",
        "* two sections\n.lib m.lib tt\n.lib m.lib res\nV1 in 0 1\nR1 in a 1k\n\
         D1 a 0 dmod\nD2 a 0 dbig\n.op\n.end\n",
    );
    let mut app = app_with_deck(&deck);
    frame(&themed_context(), &mut app, DESKTOP);

    let includes = app.state.code.netlist.diagnostics.includes();
    let lines = includes
        .iter()
        .map(|include| (include.line, include.section.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(lines, [(2, Some("tt")), (3, Some("res"))]);
    assert_eq!(includes[0].path, includes[1].path);
    let sections = includes[0]
        .sections
        .iter()
        .map(|section| section.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(sections, ["tt", "res"]);

    let state = &mut app.state;
    for _ in 0..2 {
        let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
        deck_files::show_include(
            &mut state.model,
            &mut state.code.netlist,
            &mut state.code.netlist_open_documents,
            deck_id,
            &library,
            state.workbench.messages(),
        )
        .expect("the library opens");
        let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
        assert!(deck_files::show_deck(
            &mut state.model,
            &mut state.code.netlist,
            deck_id
        ));
    }
    assert_eq!(
        state
            .code
            .netlist
            .decks
            .first_snapshot()
            .unwrap()
            .includes
            .len(),
        1
    );
}

/// An include found only in one of the project's include folders is what
/// the check reads and the run reads (NL-7).
#[test]
fn an_include_found_only_in_the_projects_include_folders_runs() {
    let folder = Folder::new();
    let models = folder.0.join("pdk");
    folder.write("pdk/diodes.inc", ".model dpdk d is=2e-14\n");
    let deck = folder.write(
        "decks/pdk.cir",
        "* pdk include\n.include diodes.inc\nV1 in 0 1\nR1 in a 1k\nD1 a 0 dpdk\n.op\n.end\n",
    );
    let mut app = app_with_deck(&deck);
    app.state
        .model
        .workspace
        .content
        .project
        .set_include_search_paths(vec![models])
        .expect("the include folder");
    app.state.model.invalidate_source_evidence();
    app.state.code.netlist.revision = app.state.code.netlist.revision.wrapping_add(1);
    frame(&themed_context(), &mut app, DESKTOP);

    let includes = app.state.code.netlist.diagnostics.includes();
    assert_eq!(includes.len(), 1, "{includes:?}");
    assert!(includes[0].path.ends_with("diodes.inc"));
    let netlist = dispatched(&mut app.state).expect("the deck runs");
    assert!(netlist.to_lowercase().contains("dpdk"), "{netlist}");
}

/// Where the navigator, left of the editor, paints `label` alone.
fn navigator_row(output: &egui::FullOutput, label: &str) -> egui::Pos2 {
    fn walk(shape: &egui::epaint::Shape, label: &str, found: &mut Vec<egui::Rect>) {
        match shape {
            egui::epaint::Shape::Text(text) if text.galley.text() == label => {
                found.push(text.visual_bounding_rect());
            }
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    walk(shape, label, found);
                }
            }
            _ => {}
        }
    }
    let mut found = Vec::new();
    for clipped in &output.shapes {
        walk(&clipped.shape, label, &mut found);
    }
    found.retain(|rect| rect.center().x < 300.0);
    assert_eq!(found.len(), 1, "one navigator row reads {label}: {found:?}");
    found[0].center()
}

/// An include row of an include in front opens the file that include
/// names from its own folder, as the engine reads it, not a file of the
/// same name beside the deck, which the deck names too.
#[test]
fn a_nested_include_opens_from_the_folder_of_the_file_that_names_it() {
    let folder = Folder::new();
    folder.write("b.inc", ".model dtop d is=1e-14\n");
    let nested = folder.write("lib/b.inc", ".model dlib d is=2e-14\n");
    let named = folder.write("lib/a.inc", "* a\n.include b.inc\n");
    let deck = folder.write(
        "deck.cir",
        "* nested\n.include b.inc\n.include lib/a.inc\nV1 in 0 1\nR1 in a 1k\nD1 a 0 dlib\n.op\n.end\n",
    );
    let mut app = app_with_deck(&deck);
    app.state.workbench.activate(Workspace::Netlist);
    app.state.workbench.navigator_visible = true;
    let found = deck_files::resolve_include(&app.state.model, &named, "b.inc");
    assert_eq!(
        found.as_deref().map(deck_files::file_identity),
        Some(deck_files::file_identity(&nested)),
        "found from the folder of the file that names it before any check"
    );
    let state = &mut app.state;
    let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        deck_id,
        &named,
        state.workbench.messages(),
    )
    .expect("a.inc opens");
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    let at = navigator_row(&frame(&ctx, &mut app, DESKTOP), "b.inc");

    let press = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let frame_with = crate::workbench::app::veriloga_design_tests::frame_with;
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![egui::Event::PointerMoved(at), press(true)],
    );
    frame_with(&ctx, &mut app, DESKTOP, vec![press(false)]);
    frame(&ctx, &mut app, DESKTOP);

    let shown = rspice_app_code::workbench::documents::netlist_document::active_deck_file_in(
        &app.state.code.netlist,
    )
    .map(|file| deck_files::file_identity(&file.path));
    assert_eq!(
        shown,
        Some(deck_files::file_identity(&nested)),
        "{:?}",
        app.state.prompt_text()
    );
}

/// New deck writes a file the deck is read from; a relative and an
/// absolute include written in it are read from there, and nothing asks
/// where the deck comes from (NL-17).
#[test]
fn a_new_deck_with_a_relative_and_an_absolute_include_runs() {
    let folder = Folder::new();
    let absolute = folder.write("lib/abs.inc", ".model dabs d is=3e-14\n");
    folder.write("rel.inc", ".model drel d is=4e-14\n");
    let path = folder.0.join("new.cir");
    let mut app = RSpiceApp::test_instance();
    assert!(
        app.state.new_deck_at(&path, true),
        "{:?}",
        app.state.prompt_text()
    );
    let text = format!(
        "* new deck\n.include rel.inc\n.include \"{}\"\nV1 in 0 1\nR1 in a 1k\n\
         D1 a 0 drel\nD2 a 0 dabs\n.op\n.end\n",
        absolute.display()
    );
    assert!(edit_deck_file(
        &mut app.state.model,
        &mut app.state.code.netlist,
        text.clone()
    ));
    deck_files::save_shown_file(&mut app.state.code.netlist, app.state.workbench.messages())
        .expect("saved");
    frame(&themed_context(), &mut app, DESKTOP);

    assert_eq!(std::fs::read_to_string(&path).expect("the deck"), text);
    assert_eq!(app.state.code.netlist.diagnostics.includes().len(), 2);
    let said = app
        .state
        .code
        .netlist
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.clone())
        .collect::<Vec<_>>();
    assert!(
        said.iter().all(|message| !message.contains("origin")),
        "{said:?}"
    );
    let netlist = dispatched(&mut app.state)
        .expect("the deck runs")
        .to_lowercase();
    assert!(
        netlist.contains("drel") && netlist.contains("dabs"),
        "{netlist}"
    );
}

/// A new file whose name says that decks include it gets no `.end`, and Run
/// keeps the deck it ran, also when the file's tab comes back to the front.
/// A file of such a name that holds a whole deck is one.
#[test]
fn a_new_file_for_decks_to_include_is_not_the_deck_run_runs() {
    let folder = Folder::new();
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.new_deck_at(&folder.0.join("amp.cir"), true));
    let run_deck = |app: &RSpiceApp| {
        let deck = app.state.code.netlist.run_deck();
        deck.map(|deck| deck.root.name()).unwrap_or_default()
    };
    assert_eq!(run_deck(&app), "amp.cir");
    for name in ["transistors.inc", "corners.lib", "npn.mod", "opamp.sub"] {
        let path = folder.0.join(name);
        assert!(app.state.new_deck_at(&path, false), "{name}");
        frame(&themed_context(), &mut app, DESKTOP);
        let text = std::fs::read_to_string(&path).expect("the file");
        assert_eq!(text, format!("* {}\n\n", &name[..name.len() - 4]));
        let front = app.state.code.netlist.front_deck();
        assert_eq!(front.map(|deck| deck.root.name()).as_deref(), Some(name));
        assert_eq!(run_deck(&app), "amp.cir", "{name}");
    }
    let netlist = &mut app.state.code.netlist;
    let tabs: Vec<_> = netlist.decks.iter().map(|deck| deck.id).collect();
    netlist.set_front(NetlistTab::Deck(tabs[0]));
    netlist.set_front(NetlistTab::Deck(tabs[1]));
    assert_eq!(run_deck(&app), "amp.cir");
    let whole = folder.write("whole.inc", "whole\nV1 a 0 1\nR1 a 0 1k\n.op\n.end\n");
    assert!(app.state.open_deck_at(&whole, false));
    assert_eq!(run_deck(&app), "whole.inc");
}

/// A project saved to another folder keeps its deck where it is: by its
/// path from the new folder when the deck is under it, else by its whole
/// path; and the session reads the deck from the same file.
#[test]
fn a_project_saved_elsewhere_keeps_its_deck_where_it_is() {
    let folder = Folder::new();
    let deck = folder.write("one/decks/amp.cir", DECK);
    let first = folder.0.join("one").join("amp.rspiceproj");
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.save_project_to_path(&first), "the project saves");
    assert!(app.state.open_deck_at(&deck, false));
    assert!(app.state.save_project_to_path(&first), "the project saves");
    let stored = |path: &std::path::Path| -> String {
        std::fs::read_to_string(path)
            .expect("the project file")
            .split_whitespace()
            .collect()
    };
    assert!(stored(&first).contains(r#"{"kind":"file","path":"decks/amp.cir"}"#));

    let parent = folder.0.join("amp.rspiceproj");
    assert!(app.state.save_project_to_path(&parent), "the project saves");

    assert!(
        stored(&parent).contains(r#"{"kind":"file","path":"one/decks/amp.cir"}"#),
        "{}",
        stored(&parent)
    );
    let reads = |app: &RSpiceApp| {
        let content = &app.state.model.workspace.content;
        content.decks[0].is_file(&deck, content.project.data_root())
    };
    assert!(reads(&app));

    std::fs::create_dir_all(folder.0.join("two")).expect("the folder");
    let elsewhere = folder.0.join("two").join("amp.rspiceproj");
    assert!(
        app.state.save_project_to_path(&elsewhere),
        "the project saves"
    );

    assert!(!stored(&elsewhere).contains(r#""path":"one/decks/amp.cir""#));
    assert!(!stored(&elsewhere).contains(r#""path":"decks/amp.cir""#));
    assert!(reads(&app));
}

/// A project saved through a path that names its folder another way than
/// the project keeps it, as a link or a `..` does, still keeps its deck by
/// its path from that folder: the two spellings are one folder.
#[test]
fn a_project_saved_through_another_spelling_of_a_folder_keeps_its_deck_by_its_path() {
    let folder = Folder::new();
    let deck = folder.write("one/decks/amp.cir", DECK);
    let first = folder.0.join("one").join("amp.rspiceproj");
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.save_project_to_path(&first), "the project saves");
    assert!(app.state.open_deck_at(&deck, false));
    assert!(app.state.save_project_to_path(&first), "the project saves");
    std::fs::create_dir_all(folder.0.join("one").join("x")).expect("the folder");

    let roundabout = folder
        .0
        .join("one")
        .join("x")
        .join("..")
        .join("..")
        .join("amp.rspiceproj");
    assert!(
        app.state.save_project_to_path(&roundabout),
        "the project saves"
    );

    let stored: String = std::fs::read_to_string(folder.0.join("amp.rspiceproj"))
        .expect("the project file")
        .split_whitespace()
        .collect();
    assert!(
        stored.contains(r#"{"kind":"file","path":"one/decks/amp.cir"}"#),
        "{stored}"
    );
}

/// A key typed in the deck is what its check, its run and Save then read:
/// the editor hands over its own text, and each reads the deck as typed.
#[test]
fn a_key_typed_in_the_deck_is_what_its_check_run_and_save_read() {
    const UNCLOSED: &str = "* typed\nV1 in 0 1\nR1 in 0 {1k\n.op\n.end\n";
    const TYPED: &str = "* typed\nV1 in 0 1\nR1 in 0 {1k}\n.op\n.end\n";
    let folder = Folder::new();
    let path = folder.write("typed.cir", UNCLOSED);
    let mut app = app_with_deck(&path);
    app.state.workbench.activate(Workspace::Netlist);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    let on_the_card = |app: &RSpiceApp| {
        app.state
            .code
            .netlist
            .diagnostics
            .iter()
            .filter(|finding| finding.is_current() && finding.line == Some(2))
            .count()
    };
    assert_ne!(on_the_card(&app), 0, "the open brace is found");

    let editor = rspice_app_code::workbench::documents::netlist_document::editor_id_in(
        &app.state.model,
        &app.state.code.netlist,
    );
    let caret = UNCLOSED.find("{1k").expect("the card") + "{1k".len();
    rspice_app_workbench::workbench::text_editor::text_editor_commands::queue_caret_char_index(
        &ctx, editor, caret,
    );
    ctx.memory_mut(|memory| memory.request_focus(editor));
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    crate::workbench::app::veriloga_design_tests::frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![egui::Event::Text("}".to_owned())],
    );
    frame(&ctx, &mut app, DESKTOP);

    assert_eq!(app.state.model.simulation.source.netlist_content, TYPED);
    assert_eq!(root(&app.state).text.as_str(), TYPED, "the deck's tab");
    assert_eq!(on_the_card(&app), 0, "the check read the closed brace");
    dispatched(&mut app.state).expect("the run reads the closed brace");
    deck_files::save_shown_file(&mut app.state.code.netlist, app.state.workbench.messages())
        .expect("saved");
    assert_eq!(std::fs::read_to_string(&path).expect("the deck"), TYPED);
}

/// The labels of the document bar's tabs.
fn tab_labels(state: &AppState) -> Vec<String> {
    rspice_app_workbench::workbench::chrome::document_bar::document_descriptors(state)
        .into_iter()
        .map(|tab| tab.label)
        .collect()
}

/// A deck deleted on disk keeps its text in its tab, which is marked
/// deleted, as VS Code marks it; the status bar and the band over the deck
/// say so once, and Save writes the file again.
#[test]
fn a_deck_deleted_on_disk_says_so_and_save_writes_it_back() {
    let folder = Folder::new();
    let path = folder.write("amp.cir", DECK);
    let mut app = app_with_deck(&path);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    std::fs::remove_file(&path).expect("deleted by another program");

    let output = show_the_page_again(&ctx, &mut app);

    assert!(root(&app.state).deleted);
    assert_eq!(root(&app.state).text, DECK);
    assert_eq!(
        app.state.prompt_text(),
        Some("amp.cir was deleted from disk.")
    );
    let painted = painted_text(&output);
    assert!(
        painted.contains("amp.cir was deleted from disk. Save writes it again."),
        "{painted}"
    );
    assert!(
        tab_labels(&app.state).contains(&"amp.cir (deleted)".to_owned()),
        "{:?}",
        tab_labels(&app.state)
    );
    app.state.workbench.prompt = None;
    show_the_page_again(&ctx, &mut app);
    assert_eq!(
        app.state.prompt_text(),
        None,
        "a later look says nothing more"
    );

    deck_files::save_shown_file(&mut app.state.code.netlist, app.state.workbench.messages())
        .expect("saved");

    assert_eq!(std::fs::read_to_string(&path).expect("the deck"), DECK);
    assert!(!root(&app.state).deleted);
    assert!(
        tab_labels(&app.state).contains(&"amp.cir".to_owned()),
        "{:?}",
        tab_labels(&app.state)
    );
    let painted = painted_text(&frame(&ctx, &mut app, DESKTOP));
    assert!(!painted.contains("deleted from disk"), "{painted}");
}

/// An include deleted on disk is marked on its tab and its band, and Save
/// writes it again; one put back where it was, as it was, is no longer
/// marked.
#[test]
fn an_include_deleted_on_disk_says_so_until_it_is_back() {
    let folder = Folder::new();
    let include = folder.write("models.inc", ".model dmod d is=1e-14\n");
    let deck = folder.write(
        "inc.cir",
        "* include\n.include models.inc\nV1 in 0 1\nR1 in a 1k\nD1 a 0 dmod\n.op\n.end\n",
    );
    let mut app = app_with_deck(&deck);
    app.state.workbench.activate(Workspace::Netlist);
    let state = &mut app.state;
    let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        deck_id,
        &include,
        state.workbench.messages(),
    )
    .expect("the include opens");
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    let kept = std::fs::read(&include).expect("the include");
    std::fs::remove_file(&include).expect("deleted by another program");

    let output = show_the_page_again(&ctx, &mut app);

    assert_eq!(
        app.state.prompt_text(),
        Some("models.inc was deleted from disk.")
    );
    assert!(
        painted_text(&output).contains("models.inc was deleted from disk. Save writes it again.")
    );
    assert!(
        tab_labels(&app.state).contains(&"models.inc (deleted)".to_owned()),
        "{:?}",
        tab_labels(&app.state)
    );

    std::fs::write(&include, &kept).expect("put back");
    show_the_page_again(&ctx, &mut app);
    assert!(
        tab_labels(&app.state).contains(&"models.inc".to_owned()),
        "{:?}",
        tab_labels(&app.state)
    );

    std::fs::remove_file(&include).expect("deleted again");
    show_the_page_again(&ctx, &mut app);
    deck_files::save_shown_file(&mut app.state.code.netlist, app.state.workbench.messages())
        .expect("saved");
    assert_eq!(std::fs::read(&include).expect("written again"), kept);
    assert!(
        tab_labels(&app.state).contains(&"models.inc".to_owned()),
        "{:?}",
        tab_labels(&app.state)
    );
}

/// A symbolic link at `link` to `target`, or the refusal of a Windows that
/// will not make one without the privilege (developer mode).
fn symbolic_link(target: &std::path::Path, link: &std::path::Path) -> Result<(), std::io::Error> {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("the link is made");
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_file(target, link) {
        // ERROR_PRIVILEGE_NOT_HELD
        assert_eq!(
            error.raw_os_error(),
            Some(1314),
            "the link is made: {error}"
        );
        return Err(error);
    }
    Ok(())
}

/// A deck opened through a symbolic link is saved to the file the link
/// leads to, as editors save through one: the link stays a link, and a
/// later save and look at the disk know the file as before.
#[test]
fn a_deck_opened_through_a_symbolic_link_saves_to_its_target_and_keeps_the_link() {
    let folder = Folder::new();
    let target = folder.write("decks/amp.cir", DECK);
    let link = folder.0.join("amp.cir");
    if let Err(error) = symbolic_link(&target, &link) {
        use std::io::Write as _;
        let _ = writeln!(
            std::io::stderr(),
            "skipped: this system will not make a symbolic link without the privilege: {error}"
        );
        return;
    }
    let mut state = opened(&link);
    let messages = state.workbench.messages();
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        EDITED.to_owned()
    ));

    deck_files::save_shown_file(&mut state.code.netlist, messages).expect("saved through the link");

    let kept = std::fs::symlink_metadata(&link).expect("the link");
    assert!(kept.file_type().is_symlink(), "the link stays a link");
    assert_eq!(
        std::fs::read_to_string(&target).expect("the target"),
        EDITED
    );
    assert_eq!(
        std::fs::read_to_string(&link).expect("through the link"),
        EDITED
    );
    assert!(!root(&state).dirty);
    assert_eq!(
        deck_files::check_disk(
            &mut state.model,
            &mut state.code.netlist,
            &mut state.code.disk_looks,
            messages
        ),
        Vec::<String>::new(),
        "the file saved is the file the tab knows"
    );
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        DECK.to_owned()
    ));
    deck_files::save_shown_file(&mut state.code.netlist, messages).expect("saved again");
    assert_eq!(std::fs::read_to_string(&target).expect("the target"), DECK);
    let names: Vec<_> = std::fs::read_dir(&folder.0)
        .expect("the folder")
        .chain(std::fs::read_dir(target.parent().expect("its folder")).expect("its folder"))
        .map(|entry| entry.expect("an entry").file_name())
        .collect();
    assert_eq!(names.len(), 3, "nothing staged is left: {names:?}");
}

/// Revert to saved on an edited deck asks first, then puts back what is on
/// disk as one step Undo takes back. Nothing to revert, nothing offered.
#[test]
fn revert_puts_back_the_file_on_disk_and_undo_brings_the_edits_back() {
    use crate::workbench::commands::vocabulary::ShellCommand;
    use rspice_app_code::workbench::documents::netlist_document::undo_netlist_edit;
    let folder = Folder::new();
    let path = folder.write("amp.cir", DECK);
    let mut app = app_with_deck(&path);
    app.state.workbench.activate(Workspace::Netlist);
    let revert = ShellCommand::RevertActiveDocument.key();
    assert!(!app.command_key_enabled(revert), "nothing to revert yet");
    assert!(edit_deck_file(
        &mut app.state.model,
        &mut app.state.code.netlist,
        EDITED.to_owned()
    ));
    assert!(app.command_key_enabled(revert));

    app.execute_command_key(revert);
    let ctx = themed_context();
    // The dialog fades in over its first frame.
    frame(&ctx, &mut app, DESKTOP);
    let painted = painted_text(&frame(&ctx, &mut app, DESKTOP));
    assert!(
        painted.contains("Revert amp.cir to the file on disk?"),
        "{painted}"
    );
    assert_eq!(
        root(&app.state).text,
        EDITED,
        "nothing changes before the answer"
    );
    super::veriloga_import::click(&ctx, &mut app, "Revert");

    assert_eq!(root(&app.state).text, DECK);
    assert!(!root(&app.state).dirty);
    assert!(!app.command_key_enabled(revert));
    assert_eq!(std::fs::read_to_string(&path).expect("the deck"), DECK);
    let messages = app.state.workbench.messages();
    let state = &mut app.state;
    undo_netlist_edit(&mut state.model, &mut state.code.netlist, messages).expect("undone");
    assert_eq!(root(&app.state).text, EDITED);
    assert!(root(&app.state).dirty);
}
