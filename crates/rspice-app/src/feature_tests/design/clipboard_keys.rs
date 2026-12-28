//! Copy, Cut and Paste by their keys, as the desktop's window layer gives
//! them, and the clipboard two RSpice windows share: what one copies the
//! other pastes, from the key and from the menu, and text of another program
//! is left alone.

use egui::{Event, FullOutput, OutputCommand, ViewportCommand};
use rspice_app_design::workbench::app::dialogs::selection::commands::floating::place_floating_paste;
use rspice_app_state::state::{ComponentType, Point};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;

use super::super::replay::Replay;
use super::stimulus_exchange::{held, rc_following};
use crate::workbench::RSpiceApp;

/// A window with an empty drawing in front.
fn window() -> Replay {
    let mut replay = Replay::of(RSpiceApp::test_instance());
    replay.app.state.workbench.activate(Workspace::Design);
    replay.frames(Vec::new());
    replay
}

/// A window with a 4k7 resistor on its drawing, selected.
fn window_with_a_part() -> Replay {
    let mut replay = window();
    let schematic = &mut replay.app.state.model.schematic;
    let id = schematic.add_component(ComponentType::Resistor, Point::new(100, -10));
    let document = schematic.document_mut_for_test();
    document.components[0].value = "4k7".to_owned();
    schematic.session.editor.selection.select_only_component(id);
    replay.frames(Vec::new());
    replay
}

/// Frames carrying `event`, and the text they put on the platform's
/// clipboard.
fn copied_by(replay: &mut Replay, event: Event) -> Option<String> {
    let texts = |output: FullOutput| {
        output
            .platform_output
            .commands
            .into_iter()
            .find_map(|command| match command {
                OutputCommand::CopyText(text) => Some(text),
                _ => None,
            })
    };
    let first = texts(replay.frame(vec![event]));
    let second = texts(replay.frame(Vec::new()));
    first.or(second)
}

/// What floats put down, and the values of the parts then on the drawing.
fn placed(replay: &mut Replay) -> Vec<String> {
    let state = &mut replay.app.state;
    assert!(place_floating_paste(
        &mut state.design.floating_paste,
        &mut state.model,
        &mut state.workbench,
    ));
    values(replay)
}

fn values(replay: &Replay) -> Vec<String> {
    let components = &replay.app.state.model.schematic.document().components;
    components
        .iter()
        .map(|component| component.value.clone())
        .collect()
}

/// What the last notice raised says.
fn said(replay: &Replay) -> String {
    let raised = replay.app.state.workbench.toasts.queued();
    raised
        .last()
        .map_or(String::new(), |notice| notice.title().to_owned())
}

#[test]
fn the_keys_copy_paste_and_cut_on_the_drawing() {
    let mut window = window_with_a_part();

    let text = copied_by(&mut window, Event::Copy).expect("Copy writes text");
    window.frames(vec![Event::Paste(text)]);
    assert_eq!(placed(&mut window), ["4k7", "4k7"]);

    let cut = copied_by(&mut window, Event::Cut);
    assert!(cut.is_some(), "Cut writes text");
    assert_eq!(values(&window), ["4k7"], "the pasted part was selected");
}

#[test]
fn what_one_window_copies_pastes_into_another() {
    let text = copied_by(&mut window_with_a_part(), Event::Copy).expect("Copy writes text");

    let mut other = window();
    other.frames(vec![Event::Paste(text)]);

    assert_eq!(placed(&mut other), ["4k7"]);
}

/// A menu's Paste has no key to bring the clipboard, so it asks for it: the
/// row is live before anything was copied here, and the answer that comes in
/// a later frame is what is pasted.
#[test]
fn a_menu_paste_takes_what_another_window_copied() {
    let text = copied_by(&mut window_with_a_part(), Event::Copy).expect("Copy writes text");
    let mut other = window();
    assert!(other.app.command_key_enabled(ids::PASTE));

    other.app.execute_command_key(ids::PASTE);
    let asks = other.frame(Vec::new()).viewport_output[&egui::ViewportId::ROOT]
        .commands
        .contains(&ViewportCommand::RequestPaste);
    assert!(asks, "Paste reads the platform's clipboard");
    assert!(other.app.state.design.floating_paste.is_none());
    other.frames(vec![Event::Paste(text)]);

    assert_eq!(placed(&mut other), ["4k7"]);
}

/// A Paste in a table's own menu asks for the clipboard as well. What comes
/// then is the table's, not the drawing's.
#[test]
fn a_paste_another_part_asked_for_does_not_reach_the_drawing() {
    let text = copied_by(&mut window_with_a_part(), Event::Copy).expect("Copy writes text");
    let mut window = window();
    rspice_ui_kit::input::request_paste(window.ctx());
    window.frame(Vec::new());

    window.frames(vec![Event::Paste(text)]);

    assert!(window.app.state.design.floating_paste.is_none());
}

/// Another program's text pastes nothing of its own, and does not keep what
/// this window copied from pasting. A copy that is damaged says so.
#[test]
fn text_of_another_program_is_left_alone() {
    let mut window = window();
    window.frames(vec![Event::Paste("R1 out 0 1k".to_owned())]);
    assert!(window.app.state.design.floating_paste.is_none());
    assert_eq!(
        said(&window),
        "The clipboard holds nothing that can be pasted here."
    );

    let mut window = window_with_a_part();
    let text = copied_by(&mut window, Event::Copy).expect("Copy writes text");
    window.frames(vec![Event::Paste("R1 out 0 1k".to_owned())]);
    assert_eq!(placed(&mut window), ["4k7", "4k7"]);

    let damaged = text.replace("\"components\":", "\"parts\":");
    window.frames(vec![Event::Paste(damaged)]);
    assert!(window.app.state.design.floating_paste.is_none());
    assert!(
        said(&window).starts_with("What was copied is damaged:"),
        "{}",
        said(&window)
    );
}

/// The Stimulus Library's Copy and Paste answer to the same keys, and carry
/// a stimulus to another window.
#[test]
fn the_keys_carry_a_stimulus_to_another_window() {
    let mut app = rc_following("bridge_cal_step");
    app.state.design.selected_stimulus_definition = Some("bridge_cal_step".to_owned());
    let mut from = Replay::of(app);
    from.app.state.workbench.activate(Workspace::Stimulus);
    from.frames(Vec::new());
    let text = copied_by(&mut from, Event::Copy).expect("Copy writes text");

    let mut to = Replay::of(RSpiceApp::test_instance());
    to.app.state.workbench.activate(Workspace::Stimulus);
    to.frames(Vec::new());
    to.frames(vec![Event::Paste(text)]);

    assert!(held(&to.app, "bridge_cal_step").is_some());
}
