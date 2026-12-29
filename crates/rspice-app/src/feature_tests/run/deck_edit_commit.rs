//! The deck page's editor, typed into, undone and redone in whole frames of
//! the application.
//!
//! A keystroke is committed to the project's deck by the end of its frame,
//! and the next frame draws the committed deck with the caret and the
//! selection where the reader left them. An edit the project refuses is
//! drawn only until the next frame, which draws the deck as the project
//! holds it, with the caret and the history as they were before it. The
//! editor raises the commit and the shell carries it out once the page has
//! drawn, before anything else the frame raised.

use egui::accesskit::Role;
use egui::{Key, Modifiers};

use super::engine_recovery_path::author_deck;
use crate::feature_tests::replay::{PRIMARY, Replay};
use crate::workbench::features;
use rspice_app_code::workbench::code::SourceFeature;
use rspice_app_code::workbench::code::commands::SourceRequest;
use rspice_app_code::workbench::code::requests::answer;
use rspice_app_code::workbench::documents::netlist_document::fixtures::{DECK_INCLUDE, seed_deck};
use rspice_app_code::workbench::documents::netlist_document::{
    NetlistRoot, OwnedNetlistReplacement, editor_id_in, open_netlist_dependency_from_root_in,
    replace_deck_files,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::chrome::document_bar::{
    activate_document, document_descriptors,
};
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_app_workbench::workbench::text_editor::text_editor_commands::queue_caret_char_index;

/// A key pressed and released.
fn key(key: Key, modifiers: Modifiers) -> Vec<egui::Event> {
    [true, false]
        .into_iter()
        .map(|pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        })
        .collect()
}

/// Typed text, in one frame.
fn typed(replay: &mut Replay, text: &str) {
    replay.frame(vec![egui::Event::Text(text.to_owned())]);
}

/// More than a second with no keystroke: the editor's next keystroke starts
/// an undo step of its own.
fn pause(replay: &mut Replay) {
    for _ in 0..11 {
        replay.frame(Vec::new());
    }
}

/// One frame of undo, or of redo.
fn undo(replay: &mut Replay) {
    replay.frame(key(Key::Z, PRIMARY));
}

fn redo(replay: &mut Replay) {
    replay.frame(key(Key::Z, PRIMARY | Modifiers::SHIFT));
}

/// The open deck's text, as the session holds it.
fn committed(replay: &Replay) -> String {
    replay
        .app
        .state
        .code
        .netlist
        .decks
        .first()
        .expect("the deck is open")
        .root
        .text
        .as_str()
        .to_owned()
}

/// The deck the editor shows.
fn shown(replay: &Replay) -> &str {
    &replay.app.state.model.simulation.source.netlist_content
}

fn caret(replay: &Replay) -> usize {
    replay.app.state.code.netlist.cursor_char_index
}

/// Whether `output` asks for the next frame at once.
fn repaints_at_once(output: &egui::FullOutput) -> bool {
    output
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .is_some_and(|viewport| viewport.repaint_delay.is_zero())
}

/// A typed character is committed by the end of its frame, and the next
/// frame draws the committed deck with the caret and the selection kept.
#[test]
fn a_keystroke_is_committed_in_its_frame_and_the_next_frame_keeps_caret_and_selection() {
    let mut replay = Replay::new();
    author_deck(&mut replay);
    let before = committed(&replay);
    let end = before.chars().count();
    assert_eq!(
        caret(&replay),
        end,
        "the caret is at the end of the typed deck"
    );

    // One frame types a character and selects it.
    let mut events = vec![egui::Event::Text("x".to_owned())];
    events.extend(key(Key::ArrowLeft, Modifiers::SHIFT));
    let output = replay.frame(events);
    assert_eq!(
        committed(&replay),
        format!("{before}x"),
        "the character is committed by the end of its frame"
    );
    assert!(
        repaints_at_once(&output),
        "the frame of the keystroke asks for the next one at once"
    );

    replay.frame(Vec::new());
    assert_eq!(
        shown(&replay),
        format!("{before}x"),
        "the next frame draws the committed deck"
    );
    assert_eq!(
        replay.app.state.code.netlist.selected_byte_range,
        Some(before.len()..before.len() + 1),
        "the selection made in the frame of the commit is kept"
    );

    // The kept selection is what the next keystroke replaces.
    typed(&mut replay, "y");
    assert_eq!(committed(&replay), format!("{before}y"));
    replay.frame(Vec::new());
    assert_eq!(
        caret(&replay),
        end + 1,
        "the caret stands after the replacement"
    );
}

/// Undo and redo in the editor step what was typed a word at a time, as the
/// editor groups typing, and each step is committed by the end of its frame.
#[test]
fn undo_and_redo_step_what_was_typed_as_the_editor_groups_it() {
    let mut replay = Replay::new();
    author_deck(&mut replay);
    pause(&mut replay);
    let before = committed(&replay);
    let end = before.chars().count();
    for text in ["a", "b", " ", "c", "d"] {
        typed(&mut replay, text);
    }
    assert_eq!(committed(&replay), format!("{before}ab cd"));

    undo(&mut replay);
    assert_eq!(
        committed(&replay),
        format!("{before}ab"),
        "the first undo takes the last word back with the space before it"
    );
    undo(&mut replay);
    assert_eq!(
        committed(&replay),
        before,
        "the second undo takes the first word back"
    );
    redo(&mut replay);
    assert_eq!(committed(&replay), format!("{before}ab"), "the redo");

    replay.frame(Vec::new());
    assert_eq!(
        shown(&replay),
        format!("{before}ab"),
        "the next frame draws the stepped deck"
    );
    assert_eq!(caret(&replay), end + 2, "the caret follows the redone text");
}

/// A word typed across frames is one undo step, two of its keys in one frame
/// among them, and a pause in typing starts the next step.
#[test]
fn a_word_typed_across_frames_is_one_undo_step_and_a_pause_starts_the_next() {
    let mut replay = Replay::new();
    author_deck(&mut replay);
    pause(&mut replay);
    let before = committed(&replay);
    typed(&mut replay, "de");
    replay.frame(vec![
        egui::Event::Text("f".to_owned()),
        egui::Event::Text("g".to_owned()),
    ]);
    pause(&mut replay);
    typed(&mut replay, "h");
    assert_eq!(committed(&replay), format!("{before}defgh"));

    undo(&mut replay);
    assert_eq!(
        committed(&replay),
        format!("{before}defg"),
        "the pause started a step"
    );
    undo(&mut replay);
    assert_eq!(
        committed(&replay),
        before,
        "the word typed across frames is one step"
    );
}

/// Past the editor's own history, undo steps the deck's own last edit back
/// and redo applies it again, each by the end of its frame.
#[test]
fn undo_past_the_editor_history_steps_the_decks_own_edit() {
    let mut replay = Replay::new();
    author_deck(&mut replay);
    let before = committed(&replay);
    let replaced = before.replace("R1 in 0 1k", "R1 in 0 2k");
    assert_ne!(replaced, before);
    replace_deck_files(
        &mut replay.app.state.model,
        &mut replay.app.state.code.netlist,
        vec![OwnedNetlistReplacement::root(&before, replaced.clone(), 1)],
        replay.app.state.workbench.messages(),
    )
    .expect("the deck is open");
    replay.frames(Vec::new());
    assert_eq!(
        shown(&replay),
        replaced,
        "the editor shows the replaced deck"
    );

    undo(&mut replay);
    assert_eq!(
        committed(&replay),
        before,
        "undo steps the replacement back"
    );
    replay.frame(Vec::new());
    assert_eq!(shown(&replay), before, "the next frame draws it");

    redo(&mut replay);
    assert_eq!(committed(&replay), replaced, "redo applies it again");
    replay.frame(Vec::new());
    assert_eq!(shown(&replay), replaced, "the next frame draws it");
}

/// A completion is one step of the editor's history: Undo takes back the
/// name it put in place, and the next Undo the typing before it.
#[test]
fn a_completion_is_one_undo_and_the_typing_before_it_is_the_next() {
    let mut replay = Replay::new();
    author_deck(&mut replay);
    pause(&mut replay);
    let before = committed(&replay);
    for text in [".", "t", "r"] {
        typed(&mut replay, text);
    }
    assert!(
        replay.app.state.code.netlist.completion_open,
        "the list is open on what is typed"
    );
    replay.frame(key(Key::Tab, Modifiers::NONE));
    replay.frame(Vec::new());
    let completed = committed(&replay);
    assert!(
        completed.starts_with(&format!("{before}.tr")) && completed.len() > before.len() + 3,
        "Tab puts the row in place: {completed:?}"
    );

    undo(&mut replay);
    assert_eq!(
        committed(&replay),
        format!("{before}.tr"),
        "Undo takes the completion back"
    );
    undo(&mut replay);
    assert_eq!(
        committed(&replay),
        before,
        "the next Undo takes the typing back"
    );
    redo(&mut replay);
    redo(&mut replay);
    assert_eq!(committed(&replay), completed, "Redo puts both back");
}

/// A caret that only moves leaves the completion list closed, whatever name
/// it lands in, and a move closes a list that is open. Typing opens it, and
/// Ctrl+Space where the caret stands; the row taken replaces the whole word
/// the caret is in.
#[test]
fn the_completion_list_opens_for_typing_and_closes_when_the_caret_moves() {
    const DECK: &str = "* walk\nV1 nout 0 1\nR1 nout nout2 1k\nR2 nout2 nout3 1k\n\
                        R3 nzz3 nout 1k\n.end";
    let mut replay = Replay::new();
    author_deck(&mut replay);
    let before = committed(&replay);
    replace_deck_files(
        &mut replay.app.state.model,
        &mut replay.app.state.code.netlist,
        vec![OwnedNetlistReplacement::root(&before, DECK.to_owned(), 1)],
        replay.app.state.workbench.messages(),
    )
    .expect("the deck is open");
    let put_caret_after = |replay: &mut Replay, text: &str| {
        let editor = editor_id_in(&replay.app.state.model, &replay.app.state.code.netlist);
        let at = DECK.find(text).expect("the deck holds it") + text.len();
        queue_caret_char_index(replay.ctx(), editor, at);
        replay.frame(Vec::new());
        replay.frame(Vec::new());
    };
    let open = |replay: &Replay| replay.app.state.code.netlist.completion_open;

    put_caret_after(&mut replay, "V1 nout");
    assert!(!open(&replay), "a caret put after a name opens nothing");
    for line in 2..=4 {
        replay.frame(key(Key::ArrowDown, Modifiers::NONE));
        replay.frame(Vec::new());
        assert_eq!(replay.app.state.code.netlist.cursor_line, line);
        assert!(!open(&replay), "the arrow walks past line {line}");
    }

    let asked = |replay: &mut Replay| {
        replay.frame(key(Key::Space, Modifiers::CTRL));
        // The deck's names are read away from the frame that asks for them.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !open(replay) {
            assert!(
                std::time::Instant::now() < deadline,
                "Ctrl+Space opens the list"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
            replay.frame(Vec::new());
        }
    };
    put_caret_after(&mut replay, "R1 no");
    asked(&mut replay);
    replay.frame(key(Key::ArrowLeft, Modifiers::NONE));
    replay.frame(Vec::new());
    assert!(!open(&replay), "a move of the caret closes the list");
    assert_eq!(committed(&replay), DECK, "nothing was written");

    // `o` typed after the n of nzz3, which no node starts with.
    put_caret_after(&mut replay, "R3 n");
    typed(&mut replay, "o");
    assert!(open(&replay), "typing opens the list");
    replay.frame(key(Key::Tab, Modifiers::NONE));
    replay.frame(Vec::new());
    let written = committed(&replay);
    let line = written.lines().nth(4).expect("the deck keeps its lines");
    assert!(
        ["nout", "nout2", "nout3"]
            .iter()
            .any(|name| line == format!("R3 {name} nout 1k")),
        "the row takes the place of the whole word: {line}"
    );
    assert!(!open(&replay), "the list closes on the row taken");
}

/// Format is one step of the page's history, after the typing before it:
/// Undo takes the formatting back, the next Undo the typing, and Redo puts
/// back the typing and then the formatting.
#[test]
fn format_is_one_undo_and_the_typing_before_it_is_the_next() {
    let mut replay = Replay::new();
    author_deck(&mut replay);
    pause(&mut replay);
    let before = committed(&replay);
    typed(&mut replay, "* typed   ");
    let typed_text = format!("{before}* typed   ");
    assert_eq!(committed(&replay), typed_text);

    replay.frame(key(Key::I, PRIMARY | Modifiers::SHIFT));
    replay.frames(Vec::new());
    let formatted = format!("{before}* typed\n");
    assert_eq!(committed(&replay), formatted, "Format takes the blanks off");

    undo(&mut replay);
    assert_eq!(
        committed(&replay),
        typed_text,
        "Undo takes the formatting back"
    );
    replay.frame(Vec::new());
    undo(&mut replay);
    assert_eq!(committed(&replay), before, "the next Undo, the typing");
    redo(&mut replay);
    assert_eq!(committed(&replay), typed_text, "Redo puts the typing back");
    replay.frame(Vec::new());
    redo(&mut replay);
    assert_eq!(
        committed(&replay),
        formatted,
        "and the next Redo the formatting"
    );
}

/// The deck the multi-file cases open: it calls a subcircuit its include
/// defines, under a name long enough that a click on the middle of the
/// call's line lands in it.
const ROOT: &str =
    "amp_tb\n.include \"models/resistor.inc\"\nX1 a b longcellname\nX2 b 0 longcellname\n.end\n";
const CALL: &str = "X1 a b longcellname";
const RENAMED_CALL: &str = "X1 a b core";
const INCLUDE: &str = ".subckt longcellname a b\nR1 a b 1k\n.ends longcellname\n";
const RENAMED_ROOT: &str =
    "amp_tb\n.include \"models/resistor.inc\"\nX1 a b core\nX2 b 0 core\n.end\n";
const RENAMED_INCLUDE: &str = ".subckt core a b\nR1 a b 1k\n.ends core\n";

/// The Netlist page showing a deck of `root` that includes a file of
/// `include`, both open, the deck in front.
fn deck_with_include(root: &str, include: &str) -> Replay {
    let mut replay = Replay::new();
    seed_deck(
        &mut replay.app.state.model,
        &mut replay.app.state.code.netlist,
        root,
        include,
    );
    replay.app.state.workbench.activate(Workspace::Netlist);
    replay.frames(Vec::new());
    replay
}

/// The text of the open deck's file `include`, the deck itself for `None`.
fn file_text(replay: &Replay, include: Option<&str>) -> String {
    replay
        .app
        .state
        .code
        .netlist
        .decks
        .first_snapshot()
        .and_then(|deck| deck.file(include).cloned())
        .map(|file| file.text.as_str().to_owned())
        .expect("the file is open")
}

/// Both files' texts, the deck's first.
fn both(replay: &Replay) -> (String, String) {
    (
        file_text(replay, None),
        file_text(replay, Some(DECK_INCLUDE)),
    )
}

/// The include opened on its own tab in front, as its row opens it.
fn open_include(replay: &mut Replay) {
    let state = &mut replay.app.state;
    open_netlist_dependency_from_root_in(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        NetlistRoot::Deck,
        DECK_INCLUDE,
        state.workbench.messages(),
    )
    .expect("the include opens");
    replay.frames(Vec::new());
}

/// The tab labelled `label` brought to the front, as a click on it does.
fn front_tab(replay: &mut Replay, label: &str) {
    let tab = document_descriptors(&replay.app.state)
        .into_iter()
        .find(|tab| tab.label == label)
        .unwrap_or_else(|| panic!("no tab is labelled {label}"));
    assert!(activate_document(&mut replay.app.state, &tab.id));
    replay.frames(Vec::new());
}

/// A click on the middle of the editor's line reading `line`, which puts the
/// caret in it and gives the editor the keyboard.
fn click_line(replay: &mut Replay, line: &str) {
    let at = replay
        .frames(Vec::new())
        .into_iter()
        .find(|control| control.role == Role::TextRun && control.value.trim_end() == line)
        .unwrap_or_else(|| panic!("the editor publishes {line:?}"))
        .center;
    replay.press_at(at);
}

/// Rename symbol on the call, through its form: F2, the new name typed over
/// the old one, and Enter.
fn rename_the_call_to(replay: &mut Replay, name: &str) {
    click_line(replay, CALL);
    let shown = replay.key(Key::F2, Modifiers::NONE);
    let field = shown
        .iter()
        .find(|control| control.label == "New name")
        .expect("F2 opens the rename form")
        .center;
    replay.press_at(field);
    replay.key(Key::A, PRIMARY);
    replay.type_text(name);
    replay.key(Key::Enter, Modifiers::NONE);
}

/// The detail of each failure the frames reported, newest last.
fn failures(replay: &Replay) -> Vec<String> {
    replay
        .app
        .state
        .workbench
        .toasts
        .queued()
        .iter()
        .map(|toast| toast.message().to_owned())
        .collect()
}

/// A rename stays a step of the page's history after typing: Undo takes the
/// typing back, then the rename, in every file it changed.
#[test]
fn a_rename_stays_undoable_after_typing() {
    let mut replay = deck_with_include(ROOT, INCLUDE);
    rename_the_call_to(&mut replay, "core");
    assert_eq!(
        both(&replay),
        (RENAMED_ROOT.to_owned(), RENAMED_INCLUDE.to_owned())
    );

    click_line(&mut replay, "X2 b 0 core");
    typed(&mut replay, "x");
    assert_ne!(file_text(&replay, None), RENAMED_ROOT, "the typing landed");

    undo(&mut replay);
    assert_eq!(file_text(&replay, None), RENAMED_ROOT, "Undo, the typing");
    replay.frame(Vec::new());
    undo(&mut replay);
    assert_eq!(
        both(&replay),
        (ROOT.to_owned(), INCLUDE.to_owned()),
        "the next Undo, the rename in both files"
    );
}

/// A rename across files is one step, taken back and put back in both files
/// at once from either file's tab, and the status line says where.
#[test]
fn a_rename_across_files_is_one_undo_from_either_tab() {
    let mut replay = deck_with_include(ROOT, INCLUDE);
    rename_the_call_to(&mut replay, "core");
    assert_eq!(
        both(&replay),
        (RENAMED_ROOT.to_owned(), RENAMED_INCLUDE.to_owned())
    );

    open_include(&mut replay);
    click_line(&mut replay, ".subckt core a b");
    undo(&mut replay);
    assert_eq!(
        both(&replay),
        (ROOT.to_owned(), INCLUDE.to_owned()),
        "Undo on the include's tab takes the rename back in both files"
    );
    assert_eq!(
        replay.app.state.prompt_text(),
        Some("Undid the rename of longcellname to core in amp.cir and resistor.inc.")
    );

    front_tab(&mut replay, "amp.cir");
    click_line(&mut replay, CALL);
    redo(&mut replay);
    assert_eq!(
        both(&replay),
        (RENAMED_ROOT.to_owned(), RENAMED_INCLUDE.to_owned()),
        "Redo on the deck's tab puts it back in both"
    );
}

/// A step a newer edit stands in the way of is kept, and the refusal names
/// the file: once that edit is taken back, Undo takes the step.
#[test]
fn an_undo_refused_by_a_newer_edit_names_the_file_and_keeps_the_step() {
    let mut replay = deck_with_include(ROOT, INCLUDE);
    rename_the_call_to(&mut replay, "core");
    open_include(&mut replay);
    click_line(&mut replay, "R1 a b 1k");
    typed(&mut replay, "x");
    let edited = file_text(&replay, Some(DECK_INCLUDE));
    assert_ne!(edited, RENAMED_INCLUDE, "the typing landed");

    let typed_line = edited.lines().nth(1).expect("the typed line").to_owned();

    front_tab(&mut replay, "amp.cir");
    click_line(&mut replay, RENAMED_CALL);
    undo(&mut replay);
    assert_eq!(
        both(&replay),
        (RENAMED_ROOT.to_owned(), edited),
        "the rename stays in both files"
    );
    assert_eq!(
        failures(&replay).last().map(String::as_str),
        Some("resistor.inc has changed since that edit, so the edit was left as it is.")
    );

    front_tab(&mut replay, "resistor.inc");
    click_line(&mut replay, &typed_line);
    undo(&mut replay);
    assert_eq!(file_text(&replay, Some(DECK_INCLUDE)), RENAMED_INCLUDE);
    front_tab(&mut replay, "amp.cir");
    click_line(&mut replay, RENAMED_CALL);
    undo(&mut replay);
    assert_eq!(
        both(&replay),
        (ROOT.to_owned(), INCLUDE.to_owned()),
        "the kept step is taken once the newer edit is"
    );
}

/// The deck's step belongs to the deck's tab: on the generated netlist's
/// tab and on the include's, Undo is not offered and changes nothing.
#[test]
fn undo_on_another_tab_never_takes_back_the_decks_step() {
    let mut replay = deck_with_include(ROOT, INCLUDE);
    let replaced = ROOT.replace("X2 b 0", "X2 b c");
    replace_deck_files(
        &mut replay.app.state.model,
        &mut replay.app.state.code.netlist,
        vec![OwnedNetlistReplacement::root(ROOT, replaced.clone(), 1)],
        replay.app.state.workbench.messages(),
    )
    .expect("the deck is open");
    replay.frames(Vec::new());

    // The deck's project has a design with nothing in it, whose generated
    // netlist has no tab while the deck's is open: Show in netlist puts it
    // in front, as here.
    let state = &mut replay.app.state;
    rspice_app_code::workbench::documents::netlist_document::front_generated(
        &mut state.model,
        &mut state.code.netlist,
    );
    replay.frames(Vec::new());
    assert!(
        !replay.app.command_availability(ids::UNDO).is_available(),
        "Undo is not offered on the generated netlist"
    );
    replay.key(Key::Z, PRIMARY);
    assert_eq!(
        file_text(&replay, None),
        replaced,
        "and Ctrl+Z changes nothing"
    );

    open_include(&mut replay);
    click_line(&mut replay, "R1 a b 1k");
    assert!(
        !replay.app.command_availability(ids::UNDO).is_available(),
        "nor on the include's tab"
    );
    undo(&mut replay);
    assert_eq!(file_text(&replay, None), replaced);

    front_tab(&mut replay, "amp.cir");
    assert!(replay.app.command_availability(ids::UNDO).is_available());
}

/// A quick fix and a section switch stay steps of the page's history after
/// typing.
#[test]
fn a_quick_fix_and_a_section_switch_stay_undoable_after_typing() {
    const FIXABLE: &str = "fix check\n.include \"models/resistor.inc\"\n.model nch nmos\nM1 d g 0 0 nchh\nV1 d 0 1\nV2 g 0 1\n.op\n.end\n";
    let mut replay = deck_with_include(FIXABLE, INCLUDE);
    replay.frames(Vec::new());
    click_line(&mut replay, "M1 d g 0 0 nchh");
    replay.frames(Vec::new());
    answer(
        &mut features::cx::<SourceFeature>(&mut replay.app),
        SourceRequest::ApplyNetlistQuickFix,
    );
    let fixed = FIXABLE.replace("nchh", "nch");
    assert_eq!(
        file_text(&replay, None),
        fixed,
        "the fix lands: {:?}",
        replay.app.state.prompt_text()
    );
    replay.frames(Vec::new());
    click_line(&mut replay, "M1 d g 0 0 nch");
    typed(&mut replay, "x");
    undo(&mut replay);
    replay.frame(Vec::new());
    undo(&mut replay);
    assert_eq!(file_text(&replay, None), FIXABLE, "the fix is taken back");

    const SECTIONED: &str = "corner check\n.include \"models/resistor.inc\"\n.lib \"corners.lib\" tt\nR1 a 0 1k\n.end\n";
    let mut replay = deck_with_include(SECTIONED, INCLUDE);
    answer(
        &mut features::cx::<SourceFeature>(&mut replay.app),
        SourceRequest::UseLibSection {
            dependency: None,
            original: SECTIONED.to_owned(),
            replacement: SECTIONED.replace(" tt", " ff"),
            selected: "Section ff is in use.".to_owned(),
        },
    );
    assert_eq!(file_text(&replay, None), SECTIONED.replace(" tt", " ff"));
    replay.frames(Vec::new());
    click_line(&mut replay, "R1 a 0 1k");
    typed(&mut replay, "x");
    undo(&mut replay);
    replay.frame(Vec::new());
    undo(&mut replay);
    assert_eq!(
        file_text(&replay, None),
        SECTIONED,
        "the section switch is taken back"
    );
}

/// Format writes an include's first line as the card it is, where a deck's
/// first line is its title and stays as written.
#[test]
fn format_writes_an_includes_first_line_and_keeps_a_decks_title() {
    const RAGGED: &str =
        "amp_tb   \n.include \"models/resistor.inc\"\nV1 a 0 1   \nR1 a 0 rmodel\n.op\n.end\n";
    const RAGGED_INCLUDE: &str = ".param rmodel=1k   \n.param rload=2k\n";
    let errors = |replay: &Replay| {
        replay
            .app
            .state
            .code
            .netlist
            .diagnostics
            .iter()
            .filter(|finding| finding.is_current())
            .map(|finding| finding.message.clone())
            .collect::<Vec<_>>()
    };
    let mut replay = deck_with_include(RAGGED, RAGGED_INCLUDE);
    answer(
        &mut features::cx::<SourceFeature>(&mut replay.app),
        SourceRequest::FormatNetlistDocument,
    );
    replay.frames(Vec::new());
    assert_eq!(
        file_text(&replay, None),
        RAGGED.replace("1   \n", "1\n"),
        "a deck's title stays as written and its cards lose their blanks: {:?} {:?}",
        replay.app.state.prompt_text(),
        errors(&replay)
    );

    open_include(&mut replay);
    answer(
        &mut features::cx::<SourceFeature>(&mut replay.app),
        SourceRequest::FormatNetlistDocument,
    );
    replay.frames(Vec::new());
    assert_eq!(
        file_text(&replay, Some(DECK_INCLUDE)),
        RAGGED_INCLUDE.replace("   \n", "\n"),
        "the include's first line loses its blanks: {:?} {:?}",
        replay.app.state.prompt_text(),
        errors(&replay)
    );
}
