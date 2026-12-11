//! The Simulate workspace's tests rail and toolbar driven through whole
//! frames of the application, as a reader's pointer drives them: the rail
//! header's New test button, the toolbar's Add analysis…, Check and
//! Compare with…, and the divider between the tests and Setup, which a
//! session keeps.

use std::collections::HashMap;

use egui::accesskit::Role;
use egui::{Modifiers, PointerButton, Pos2, pos2, vec2};
use rspice_app_state::workbench::workspace::Workspace;

use crate::feature_tests::replay::{Control, Replay, only};
use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;

/// What the divider between the tests and Setup is announced as.
const DIVIDER: &str = "Divider between the tests and Setup";

/// The application with a project open on the Simulate workspace.
fn simulate() -> Replay {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Simulate);
    Replay::of(app)
}

/// The one button whose name starts with `name`: a tool's name carries its
/// key after it.
fn button<'a>(controls: &'a [Control], name: &str) -> &'a Control {
    let found: Vec<&Control> = controls
        .iter()
        .filter(|control| control.role == Role::Button && control.label.starts_with(name))
        .collect();
    let [button] = found.as_slice() else {
        panic!(
            "expected one button named {name:?}, found {:?}",
            found
                .iter()
                .map(|control| &control.label)
                .collect::<Vec<_>>()
        );
    };
    button
}

/// The tests in the rail's order, by name.
fn tests(app: &RSpiceApp) -> Vec<String> {
    let setup = &app.state.model.sim_setup;
    setup
        .plan_order()
        .into_iter()
        .map(|id| setup.plan_name(id).expect("a named test").to_string())
        .collect()
}

/// The rail header's + makes a test, opens it, and opens its name in its row
/// for typing, as the row menu's New test does.
#[test]
fn the_rail_headers_new_test_button_makes_a_test_and_opens_its_name() {
    let mut replay = simulate();
    let before = tests(&replay.app);
    let shown = replay.frames(Vec::new());
    only(&shown, "Tests, 1", Role::Heading);
    let at = only(&shown, "New test", Role::Button).center;

    let after = replay.press_at(at);
    let now = tests(&replay.app);
    assert_eq!(now.len(), before.len() + 1, "{now:?}");
    let opened = replay
        .app
        .state
        .model
        .sim_setup
        .active_plan_name()
        .to_string();
    assert!(!before.contains(&opened), "the new test is the open one");
    assert!(
        after
            .iter()
            .any(|control| control.role == Role::TextInput && control.value == opened),
        "the new test's name is open for typing: {opened}"
    );
    only(&after, "Tests, 2", Role::Heading);

    // The name field has the keyboard, its name selected whole.
    replay.type_text("Load sweep\n");
    assert_eq!(
        replay.app.state.model.sim_setup.active_plan_name().as_str(),
        "Load sweep"
    );
}

/// Each tool on the Simulate toolbar runs its command: Add analysis… opens
/// the catalogue, Check checks the open test, and Compare with… opens the
/// comparison, greyed with its reason while the project holds one test.
#[test]
fn each_simulate_tool_runs_its_command() {
    let mut replay = simulate();
    let shown = replay.frames(Vec::new());

    let at = button(&shown, "Add analysis\u{2026}").center;
    replay.press_at(at);
    assert!(
        replay.app.state.model.sim_setup.session.palette_open,
        "Add analysis\u{2026} opens the catalogue"
    );
    replay.key(egui::Key::Escape, Modifiers::NONE);
    assert!(!replay.app.state.model.sim_setup.session.palette_open);

    let shown = replay.frames(Vec::new());
    let at = button(&shown, "Check").center;
    replay.press_at(at);
    let preflight = &replay.app.state.runs.preflight;
    assert!(
        preflight.checking.is_some() || preflight.report.is_some(),
        "Check checks the open test"
    );

    // One test has nothing to be compared with: the press does nothing.
    let shown = replay.frames(Vec::new());
    let at = button(&shown, "Compare with\u{2026}").center;
    replay.press_at(at);
    assert!(replay.app.state.simulate.simulation_workflow.is_none());

    replay
        .app
        .state
        .model
        .add_test("Corners")
        .expect("the project takes a second test");
    let shown = replay.frames(Vec::new());
    let at = button(&shown, "Compare with\u{2026}").center;
    replay.press_at(at);
    assert!(
        matches!(
            replay.app.state.simulate.simulation_workflow,
            Some(rspice_app_simulate::workbench::state::SimulationWorkflowDialog::CompareTests(_))
        ),
        "Compare with\u{2026} opens the comparison"
    );
}

/// What the eframe storage holds of one session.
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

/// The divider's centre in the last frame.
fn divider(controls: &[Control]) -> Pos2 {
    only(controls, DIVIDER, Role::Splitter).center
}

/// The pointer pressed at `from`, carried to `to` over several frames and
/// let go there.
fn drag(replay: &mut Replay, from: Pos2, to: Pos2) -> Vec<Control> {
    let edge = |at, pressed| egui::Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    replay.frames(vec![egui::Event::PointerMoved(from), edge(from, true)]);
    for step in 1..=4 {
        let at = from + (to - from) * (step as f32 / 4.0);
        replay.frames(vec![egui::Event::PointerMoved(at)]);
    }
    replay.frames(vec![edge(to, false)])
}

/// The divider dragged up stays where it was left, and a session keeps it:
/// the next launch draws the tests list at the height the reader gave it.
#[test]
fn the_divider_between_the_tests_and_setup_is_kept_by_the_session() {
    let mut replay = simulate().sized(vec2(1600.0, 900.0));
    for name in ["Corners", "Load sweep", "Monte Carlo yield", "Noise check"] {
        replay
            .app
            .state
            .model
            .add_test(name)
            .expect("the project takes the test");
    }
    let shown = replay.frames(Vec::new());
    let from = divider(&shown);
    assert_eq!(replay.app.state.workbench.tests_list_height, None);

    let to = pos2(from.x, from.y - 90.0);
    let dropped = drag(&mut replay, from, to);
    let height = replay
        .app
        .state
        .workbench
        .tests_list_height
        .expect("the drag sets the list's height");
    let left = divider(&dropped);
    assert!(
        (left.y - to.y).abs() <= 1.0,
        "the divider stays where it was let go: {left:?} for {to:?}"
    );

    let mut storage = MemoryStorage::default();
    replay.app.state.store_session(&mut storage);
    let mut restored = AppState::restore_eframe_session(&storage).expect("the session restores");
    crate::workbench::app_state::services_access::initialize_from_session(&mut restored);
    assert_eq!(restored.workbench.tests_list_height, Some(height));

    let mut app = RSpiceApp::test_instance();
    app.state = restored;
    let mut reopened = Replay::of(app).sized(vec2(1600.0, 900.0));
    reopened.app.state.workbench.activate(Workspace::Simulate);
    let shown = reopened.frames(Vec::new());
    assert!(
        (divider(&shown).y - left.y).abs() <= 1.0,
        "the next launch draws the divider where it was left"
    );
}
