//! The tests list driven through replayed input over the real store: what a
//! click, a double-click, a tick, the keys and the row menu do to the
//! project's tests, and that each is one Undo step.

use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, pos2, vec2};

use super::*;
use crate::product::{AnalysisInstanceId, ContentDigest};
use crate::state::{
    AnalysisResultSourceDomain, PreparedRunTaskReceipt, PreparedSourceCheckReceipt, SimulationRun,
};
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;

/// A harness and the context it draws the list in.
struct Driver {
    harness: FeatureHarness<SimulateFeature>,
    ctx: egui::Context,
}

impl Driver {
    fn new() -> Self {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut driver = Self {
            harness: SimulateTestHost::harness(),
            ctx,
        };
        let first = driver.open_id();
        driver.harness.model.rename_test(first, "ota_ac").unwrap();
        driver.frame(Vec::new());
        driver
    }

    /// Draw one frame with `events`, then carry out what the list asked.
    fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
        self.frame_held(events, Modifiers::default())
    }

    /// Draw one frame with `events` while `held` is held down.
    fn frame_held(&mut self, events: Vec<Event>, held: Modifiers) -> egui::FullOutput {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(320.0, 640.0))),
            events,
            modifiers: held,
            ..Default::default()
        };
        let harness = &mut self.harness;
        self.ctx.run_ui(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut cx = harness.cx();
                let actions = tests_list(ui, cx.model, None, &mut cx.state.tests_list);
                apply_tests_actions(ui.ctx(), &mut cx, actions);
            });
        })
    }

    /// Where the row naming `name` stands, by the accessibility tree.
    fn row(&mut self, name: &str) -> Pos2 {
        let output = self.frame(Vec::new());
        let bounds = output
            .platform_output
            .accesskit_update
            .expect("an accessibility tree")
            .nodes
            .into_iter()
            .find(|(_, node)| {
                node.role() != egui::accesskit::Role::CheckBox
                    && node.label().is_some_and(|label| {
                        label == name || label.starts_with(&format!("{name}, "))
                    })
            })
            .and_then(|(_, node)| node.bounds())
            .unwrap_or_else(|| panic!("a row named {name}"));
        pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        )
    }

    fn press(&mut self, at: Pos2, button: PointerButton, modifiers: Modifiers) {
        let edge = |pressed| Event::PointerButton {
            pos: at,
            button,
            pressed,
            modifiers,
        };
        self.frame_held(
            vec![Event::PointerMoved(at), edge(true), edge(false)],
            modifiers,
        );
        self.frame(Vec::new());
    }

    fn click(&mut self, name: &str, modifiers: Modifiers) {
        let at = self.row(name);
        self.press(at, PointerButton::Primary, modifiers);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        self.frame(vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }]);
        self.frame(Vec::new());
    }

    /// Choose `item` in the row menu of the row naming `name`.
    fn menu(&mut self, name: &str, item: &str) {
        let at = self.row(name);
        self.press(at, PointerButton::Secondary, Modifiers::default());
        let output = self.frame(Vec::new());
        let bounds = output
            .platform_output
            .accesskit_update
            .expect("an accessibility tree")
            .nodes
            .into_iter()
            .find(|(_, node)| node.label().is_some_and(|label| label == item))
            .and_then(|(_, node)| node.bounds())
            .unwrap_or_else(|| panic!("a menu item {item}"));
        let at = pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        );
        self.press(at, PointerButton::Primary, Modifiers::default());
    }

    fn type_text(&mut self, text: &str) {
        self.frame(vec![
            Event::Key {
                key: Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            },
            Event::Text(text.to_owned()),
        ]);
        self.key(Key::Enter, Modifiers::default());
    }

    fn open_id(&self) -> SimulationPlanId {
        self.harness
            .model
            .sim_setup
            .stable_analysis_plan()
            .unwrap()
            .id()
    }

    fn open(&self) -> String {
        self.harness.model.sim_setup.active_plan_name().to_string()
    }

    fn names(&self) -> Vec<String> {
        let setup = &self.harness.model.sim_setup;
        setup
            .plan_order()
            .into_iter()
            .map(|id| setup.plan_name(id).unwrap().to_string())
            .collect()
    }

    fn id_of(&self, name: &str) -> SimulationPlanId {
        let setup = &self.harness.model.sim_setup;
        setup
            .plan_order()
            .into_iter()
            .find(|id| {
                setup
                    .plan_name(*id)
                    .is_some_and(|named| named.as_str() == name)
            })
            .unwrap()
    }

    fn undo(&mut self) {
        self.harness
            .model
            .undo_simulation_setup()
            .expect("a step to undo")
            .expect("the step is undone");
        self.frame(Vec::new());
    }

    fn add(&mut self, name: &str) {
        self.harness.model.add_test(name).unwrap();
        self.frame(Vec::new());
    }

    fn prompt(&self) -> Option<String> {
        self.harness
            .wb
            .prompt
            .as_ref()
            .map(|prompt| prompt.text.clone())
    }
}

/// One kept run whose receipt names the test `id`.
fn run_of(id: SimulationPlanId, sequence: u64) -> SimulationRun {
    let revision = crate::product::ObjectRevision::INITIAL;
    let digest = |byte: u8| ContentDigest::from_bytes([byte; 32]);
    let receipt = PreparedRunReceipt::new(crate::state::PreparedRunReceiptInput {
        source_domain: AnalysisResultSourceDomain::SimulationPlan,
        simulation_plan_id: Some(id),
        project_revision: revision,
        prepared_snapshot_digest: digest(1),
        source_content_digest: digest(2),
        source_check_receipt: PreparedSourceCheckReceipt::SchematicDrc(digest(3)),
        project_model_sources: Vec::new(),
        specifications: Vec::new(),
        specification_policy: rspice_results::specification::PreparedSpecificationPolicy::default(),
        tasks: vec![
            PreparedRunTaskReceipt::new(
                AnalysisInstanceId::new(),
                revision,
                Vec::new(),
                5,
                digest(4),
            )
            .expect("a valid task receipt"),
        ],
    })
    .expect("a valid run receipt");
    SimulationRun::new_prepared(sequence, receipt)
}

/// A click opens a test, and the list keeps the order the reader set.
#[test]
fn a_click_opens_the_test_and_the_list_keeps_its_order() {
    let mut driver = Driver::new();
    driver.add("ota_tran");
    driver.add("bias");
    assert_eq!(driver.names(), ["ota_ac", "ota_tran", "bias"]);
    driver.click("ota_ac", Modifiers::default());
    assert_eq!(driver.open(), "ota_ac");
    driver.key(Key::ArrowDown, Modifiers::default());
    assert_eq!(driver.open(), "ota_tran", "Down opens the test below");
    driver.key(Key::ArrowDown, Modifiers::ALT);
    assert_eq!(
        driver.names(),
        ["ota_ac", "bias", "ota_tran"],
        "Alt+Down moves it"
    );
    driver.undo();
    assert_eq!(driver.names(), ["ota_ac", "ota_tran", "bias"]);
}

/// A double-click names the test in its row; Escape leaves the name.
#[test]
fn a_double_click_renames_the_test_in_place() {
    let mut driver = Driver::new();
    driver.add("ota_tran");
    let at = driver.row("ota_ac");
    let edge = |pressed| Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::default(),
    };
    driver.frame(vec![
        Event::PointerMoved(at),
        edge(true),
        edge(false),
        edge(true),
        edge(false),
    ]);
    driver.frame(Vec::new());
    driver.type_text("ota_pvt");
    assert_eq!(driver.names(), ["ota_pvt", "ota_tran"]);
    driver.undo();
    assert_eq!(driver.names(), ["ota_ac", "ota_tran"]);

    driver.click("ota_tran", Modifiers::default());
    driver.key(Key::F2, Modifiers::default());
    driver.frame(vec![Event::Text("x".to_owned())]);
    driver.key(Key::Escape, Modifiers::default());
    assert_eq!(
        driver.names(),
        ["ota_ac", "ota_tran"],
        "Escape keeps the name"
    );
}

/// Ctrl+click selects several tests; a tick on one of them and Delete act
/// on all of them, each as one step.
#[test]
fn several_selected_tests_are_ticked_and_deleted_together() {
    let mut driver = Driver::new();
    driver.add("ota_tran");
    driver.add("bias");
    driver.click("ota_ac", Modifiers::default());
    driver.click("bias", Modifiers::COMMAND);
    assert_eq!(driver.open(), "ota_ac", "Ctrl+click does not open");

    // The tick sits on the row's inset, before its name.
    let at = driver.row("bias");
    driver.press(
        pos2(14.0, at.y),
        PointerButton::Primary,
        Modifiers::default(),
    );
    let setup = &driver.harness.model.sim_setup;
    assert_eq!(setup.plan_enabled(driver.id_of("ota_ac")), Some(false));
    assert_eq!(setup.plan_enabled(driver.id_of("bias")), Some(false));
    assert_eq!(setup.plan_enabled(driver.id_of("ota_tran")), Some(true));

    driver.click("bias", Modifiers::COMMAND);
    driver.click("bias", Modifiers::COMMAND);
    driver.key(Key::Delete, Modifiers::default());
    assert_eq!(driver.names(), ["ota_tran"]);
    assert_eq!(driver.open(), "ota_tran");
    driver.undo();
    assert_eq!(driver.names(), ["ota_ac", "ota_tran", "bias"]);
    driver.undo();
    let setup = &driver.harness.model.sim_setup;
    assert_eq!(setup.plan_enabled(driver.id_of("ota_ac")), Some(true));
    assert_eq!(setup.plan_enabled(driver.id_of("bias")), Some(true));
}

/// The row menu adds, duplicates and moves tests; a new test opens with its
/// name ready to type.
#[test]
fn the_row_menu_adds_duplicates_and_moves_tests() {
    let mut driver = Driver::new();
    driver.menu("ota_ac", "New test");
    assert_eq!(driver.names(), ["ota_ac", "Test"]);
    assert_eq!(driver.open(), "Test");
    driver.type_text("ota_tran");
    assert_eq!(driver.names(), ["ota_ac", "ota_tran"]);

    driver.menu("ota_ac", "Duplicate");
    assert_eq!(driver.names(), ["ota_ac", "ota_ac copy", "ota_tran"]);
    assert_eq!(driver.open(), "ota_ac copy");
    driver.click("ota_ac copy", Modifiers::default());
    driver.key(Key::D, Modifiers::COMMAND);
    assert_eq!(
        driver.names(),
        ["ota_ac", "ota_ac copy", "ota_ac copy 2", "ota_tran"],
        "Ctrl+D duplicates"
    );

    driver.menu("ota_tran", "Move up");
    assert_eq!(
        driver.names(),
        ["ota_ac", "ota_ac copy", "ota_tran", "ota_ac copy 2"]
    );
    driver.undo();
    driver.undo();
    assert_eq!(driver.names(), ["ota_ac", "ota_ac copy", "ota_tran"]);
}

/// A deleted test's runs stay in Results, and the status bar says so; its
/// row showed its newest run.
#[test]
fn deleting_a_test_keeps_its_runs_and_says_so() {
    let mut driver = Driver::new();
    driver.add("ota_tran");
    let tran = driver.id_of("ota_tran");
    let runs = &mut driver.harness.model.simulation.retained.runs;
    runs.push(run_of(tran, 3));
    runs.push(run_of(tran, 4));
    let _ = driver.row("ota_tran, Run 4");
    driver.menu("ota_tran", "Delete");
    assert_eq!(driver.names(), ["ota_ac"]);
    assert_eq!(driver.harness.model.simulation.retained.runs.len(), 2);
    assert_eq!(
        driver.prompt().as_deref(),
        Some("ota_tran's 2 runs stay in Results.")
    );
}
