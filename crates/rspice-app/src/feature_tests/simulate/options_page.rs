//! The Options page in whole frames of the application. A field holds what
//! is typed while it has the keyboard and commits when it lets go of it, by
//! Enter or by moving on, into the deck's options; right-clicking a field
//! resets it to its default, and the bar's Reset to defaults puts back every
//! field as one step of Undo. A test drawn from a schematic has no deck
//! whose policy Behaviour could follow.

use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, vec2};
use rspice_app_state::state::SimulationPage;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_simulation_contract::options::SimulationOptions;

use crate::feature_tests::replay::{Control, PRIMARY, Replay, only};
use crate::workbench::RSpiceApp;

/// `app` on the Options page, in a window tall enough to show all of it.
fn options_page(app: RSpiceApp) -> Replay {
    let mut replay = Replay::of(app).sized(vec2(1600.0, 1800.0));
    replay.app.state.workbench.activate(Workspace::Simulate);
    replay.app.state.simulate.simulation_page = SimulationPage::Solver;
    replay.frames(Vec::new());
    replay
}

/// The lines of the `.OPTIONS` cards the plan's options put in the deck.
fn option_lines(app: &RSpiceApp) -> Vec<String> {
    app.state
        .model
        .sim_setup
        .options_block()
        .lines()
        .map(|line| line.trim().to_owned())
        .collect()
}

/// The field `label` pressed and `text` typed over what it holds, the caret
/// left in it.
fn type_over(replay: &mut Replay, label: &str, text: &str) {
    replay.click(label, Role::TextInput);
    replay.key(Key::A, PRIMARY);
    replay.type_text(text);
}

/// The plan's options in their stored form.
fn stored(app: &RSpiceApp) -> serde_json::Value {
    serde_json::to_value(&app.state.model.sim_setup.options).expect("the options serialize")
}

/// Every typed field, a value it takes, and the line the deck states it in.
const TYPED: [(&str, &str, &str); 20] = [
    ("Relative tolerance", "2e-3", "+ RELTOL=2e-3"),
    ("Voltage tolerance", "2e-6", "+ VNTOL=2e-6"),
    ("Current tolerance", "2e-12", "+ IABSTOL=2e-12"),
    ("Charge tolerance", "2e-14", "+ CHGTOL=2e-14"),
    ("Residual tolerance", "2e-3", "+ RESIDUAL_RELTOL=2e-3"),
    ("GMIN", "2e-12", "+ GMIN=2e-12"),
    ("DC iterations", "70", "+ ITL1=70"),
    ("Node shunt to ground", "1e9", "+ RSHUNT=1e9"),
    ("Bypass tolerance", "2e-3", "+ BYPASSRELTOL=2e-3"),
    ("Bypass voltage", "2e-6", "+ BYPASSABSTOL=2e-6"),
    ("Minimum timestep", "2e-15", "+ MINTIMESTEP=2e-15"),
    ("Maximum timestep", "1u", "+ MAXTIMESTEP=1e-6"),
    ("Timestep iterations", "9", "+ ITL4=9"),
    ("Truncation factor", "5", "+ TRTOL=5"),
    ("Relative step error", "1e-4", "+ RELTOL=1e-4"),
    ("Absolute step error", "1e-9", "+ ABSTOL=1e-9"),
    ("Pivot threshold", "1e-2", "+ PIVREL=1e-2"),
    ("Absolute pivot", "1e-12", "+ PIVTOL=1e-12"),
    ("TNOM", "25", "+ TNOM=25"),
    ("Random seed", "42", "+ SEED=42"),
];

/// Each typed field commits when it lets go of the keyboard, by Enter or by
/// Tab moving on, and not before: the deck's options then state the value.
/// The bypass bounds are typed with Device bypass on, the only time they
/// reach the deck.
#[test]
fn every_field_commits_on_enter_or_on_moving_on_and_reaches_the_deck() {
    let mut app = RSpiceApp::test_instance();
    let options = SimulationOptions {
        bypass_enabled: true,
        ..app.state.model.sim_setup.options.clone()
    };
    app.state.model.sim_setup.commit_options(&options);
    let mut replay = options_page(app);

    for (index, (label, typed, line)) in TYPED.into_iter().enumerate() {
        let before = stored(&replay.app);
        type_over(&mut replay, label, typed);
        assert_eq!(
            stored(&replay.app),
            before,
            "{label} holds {typed} while it has the keyboard"
        );
        let leave = if index % 2 == 0 { Key::Enter } else { Key::Tab };
        replay.key(leave, Modifiers::NONE);
        let lines = option_lines(&replay.app);
        assert!(
            lines.iter().any(|stated| stated == line),
            "{label} let go by {leave:?} states {line}: {lines:?}"
        );
    }
}

/// A press of the secondary button at the field `label`'s centre.
fn right_click(replay: &mut Replay, label: &str) {
    let at = only(&replay.frames(Vec::new()), label, Role::TextInput).center;
    let press = |pressed| Event::PointerButton {
        pos: at,
        button: PointerButton::Secondary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    replay.frames(vec![Event::PointerMoved(at), press(true)]);
    replay.frames(vec![press(false)]);
}

/// A field's right-click Reset to default puts its default back and leaves
/// the other fields alone; the bar's Reset to defaults puts back every
/// field, and one Undo takes the whole reset back.
#[test]
fn a_field_resets_from_its_menu_and_the_page_resets_from_the_bar() {
    let mut replay = options_page(RSpiceApp::test_instance());
    type_over(&mut replay, "Relative tolerance", "2e-3");
    replay.key(Key::Enter, Modifiers::NONE);
    type_over(&mut replay, "GMIN", "1e-9");
    replay.key(Key::Enter, Modifiers::NONE);

    right_click(&mut replay, "Relative tolerance");
    replay.click("Reset to default", Role::Button);
    let options = &replay.app.state.model.sim_setup.options;
    assert_eq!((options.reltol, options.gmin), (1e-3, 1e-9));
    let edited = stored(&replay.app);

    replay.click("Reset to defaults", Role::Button);
    assert_eq!(
        stored(&replay.app),
        serde_json::to_value(SimulationOptions::default()).unwrap(),
        "every field is back to its default"
    );
    replay.app.execute_command_key(ids::UNDO);
    assert_eq!(stored(&replay.app), edited, "one Undo takes the reset back");
}

/// What the open list offers.
fn offered(controls: &[Control]) -> Vec<String> {
    controls
        .iter()
        .filter(|control| control.role == Role::ListBoxOption)
        .map(|control| control.label.clone())
        .collect()
}

/// Behaviour offers RSpice and the two compatible dialects on a test drawn
/// from a schematic, and not "As the netlist says": such a test has no deck
/// of its own whose policy it could follow. A netlist test has no Options
/// page; Simulate lists the deck's own statements in its place.
#[test]
fn behaviour_offers_rspice_and_the_compatible_dialects_on_a_drawn_test() {
    let mut replay = options_page(RSpiceApp::test_instance());
    let listed = offered(&replay.click("Behaviour", Role::ComboBox));
    assert_eq!(listed, ["RSpice", "ngspice compatible", "Xyce compatible"]);

    let mut app = RSpiceApp::test_instance();
    assert!(app.state.open_test_deck(
        "netlist\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n".to_owned(),
        None,
        "netlist.sp",
    ));
    assert!(app.state.is_netlist_first_without_schematic());
    let controls = options_page(app).frames(Vec::new());
    assert!(
        controls.iter().any(|control| control.label == "Deck setup"),
        "a netlist test's Simulate lists the deck's own setup"
    );
    assert!(
        !controls.iter().any(|control| control.label == "Behaviour"),
        "and has no Options page to choose a behaviour on"
    );
}
