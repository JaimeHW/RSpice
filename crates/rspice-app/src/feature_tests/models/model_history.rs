//! Undo and Redo while a model is being edited step the model's own history,
//! from the keyboard and from the Edit menu, whichever tab is open.

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use rspice_app_models::workbench::surfaces::workspace::open_new_card;
use rspice_app_state::workbench::workspace::Workspace;

use crate::feature_tests::replay::Replay;

/// The text of the model being edited.
fn text(replay: &Replay) -> String {
    let edit = replay.app.state.models.workspace.editing.as_ref();
    edit.expect("a model is open").text.to_string()
}

#[test]
fn undo_steps_the_model_being_edited_from_every_tab() {
    let mut replay = Replay::new().sized(egui::vec2(1600.0, 900.0));
    let state = &mut replay.app.state;
    state.workbench.activate(Workspace::Models);
    open_new_card(&mut state.models.workspace, "DX", "D");
    replay.frames(Vec::new());
    let first = text(&replay);

    // Typed in the Text tab: a word is one step, and the keyboard is still
    // in the text.
    replay.click("Text of DX", Role::MultilineTextInput);
    replay.key(Key::End, Modifiers::COMMAND);
    for letter in ["\n", "*", "a", "b"] {
        replay.type_text(letter);
    }
    let typed = text(&replay);
    assert_eq!(typed, format!("{first}\n*ab"));
    replay.key(Key::Z, Modifiers::COMMAND);
    let undone = text(&replay);
    assert!(
        undone.len() < typed.len() - 1,
        "a word goes at once: {undone:?}"
    );
    replay.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
    assert_eq!(text(&replay), typed);

    // From the other tabs the same history, by key and by menu.
    for tab in ["Parameters", "Datasheet"] {
        replay.click(tab, Role::Tab);
        replay.key(Key::Z, Modifiers::COMMAND);
        assert_eq!(text(&replay), undone, "Ctrl+Z on {tab}");
        replay.choose_command("Redo");
        assert_eq!(text(&replay), typed, "Edit > Redo on {tab}");
        replay.choose_command("Undo");
        assert_eq!(text(&replay), undone, "Edit > Undo on {tab}");
        replay.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
        assert_eq!(text(&replay), typed, "Ctrl+Shift+Z on {tab}");
    }
}

/// The Value cell of `parameter` on the Parameters tab.
fn value_cell(replay: &mut Replay, parameter: &str) -> egui::Pos2 {
    let shown = replay.frames(Vec::new());
    let head = format!("Parameter: {parameter},");
    let row = shown
        .iter()
        .find(|control| control.role == Role::Row && control.label.starts_with(&head))
        .unwrap_or_else(|| panic!("{parameter} has a row"))
        .center;
    shown
        .iter()
        .filter(|control| control.role == Role::Button && control.label.starts_with("Edit Value: "))
        .map(|control| control.center)
        .min_by(|a, b| (a.y - row.y).abs().total_cmp(&(b.y - row.y).abs()))
        .expect("a value can be edited")
}

/// A tap at `at`, its press and its release in one frame, as a touchpad and a
/// slow frame give them.
fn tap(replay: &mut Replay, at: egui::Pos2) {
    replay.frames(vec![egui::Event::PointerMoved(at)]);
    let press = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    replay.frames(vec![press(true), press(false)]);
}

/// A tap from one value to the next ends the first and opens the second in
/// one frame. What was typed in the first is written, and a value only looked
/// at leaves the card as it was: no default, no rounded figure.
#[test]
fn a_tap_from_one_parameter_to_the_next_writes_what_was_typed_and_no_more() {
    let mut replay = Replay::new().sized(egui::vec2(1600.0, 900.0));
    let state = &mut replay.app.state;
    state.workbench.activate(Workspace::Models);
    open_new_card(&mut state.models.workspace, "DX", "D");
    replay.frames(Vec::new());
    replay.click("Parameters", Role::Tab);
    let empty = text(&replay);

    let open = |replay: &mut Replay, parameter: &str| {
        let at = value_cell(replay, parameter);
        tap(replay, at);
    };
    open(&mut replay, "IS");
    open(&mut replay, "N");
    assert_eq!(text(&replay), empty, "IS and N were only looked at");

    replay.type_text("1.2345678");
    open(&mut replay, "RS");
    let one = text(&replay);
    assert!(one.contains("N=1.2345678"), "{one}");
    replay.type_text("0.5");
    open(&mut replay, "N");
    let two = text(&replay);
    assert!(
        two.contains("N=1.2345678") && two.contains("RS=0.5"),
        "{two}"
    );
    open(&mut replay, "IS");
    assert_eq!(text(&replay), two, "N keeps every figure it was given");
}

/// Escape in an open cell drops what was typed there and leaves the editor
/// open.
#[test]
fn escape_in_an_open_parameter_leaves_the_editor_open() {
    let mut replay = Replay::new().sized(egui::vec2(1600.0, 900.0));
    let state = &mut replay.app.state;
    state.workbench.activate(Workspace::Models);
    open_new_card(&mut state.models.workspace, "DX", "D");
    replay.frames(Vec::new());
    let before = text(&replay);
    replay.click("Parameters", Role::Tab);
    let shown = replay.frames(Vec::new());
    let cell = shown
        .iter()
        .find(|control| control.role == Role::Button && control.label.starts_with("Edit Value: "))
        .expect("a value can be edited");
    replay.press_at(cell.center);
    replay.type_text("7");
    replay.key(Key::Escape, Modifiers::NONE);
    assert!(replay.app.state.models.workspace.editor_shown);
    assert_eq!(text(&replay), before, "what was typed is dropped");
}
