//! The tests list driven through replayed input over the real store: what a
//! click, a double-click, a tick, the keys and the row menu do to the
//! project's tests, and that each is one Undo step.

use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, pos2, vec2};
use rspice_ui_kit::raster::HeadlessContext as _;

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
    /// The check the list reads, as the navigator hands it the last one.
    report: Option<crate::state::PreflightReport>,
}

impl Driver {
    fn new() -> Self {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut driver = Self {
            harness: SimulateTestHost::harness(),
            ctx,
            report: None,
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
    fn frame_held(&mut self, mut events: Vec<Event>, held: Modifiers) -> egui::FullOutput {
        events.insert(0, egui::Event::ModifiersChanged(held));
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(320.0, 640.0))),
            events,
            ..Default::default()
        };
        let harness = &mut self.harness;
        let report = self.report.as_ref();
        self.ctx.run_headless(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut cx = harness.cx();
                let actions = tests_list(ui, cx.model, report, &mut cx.state.tests_list);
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

    /// The row naming `name`: what it says, its second line, and where it
    /// stands, by the accessibility tree.
    fn read_row(&mut self, name: &str) -> (String, String, Rect) {
        let output = self.frame(Vec::new());
        let names = |label: &str| {
            let label = ["Warning: ", "Error: "]
                .iter()
                .find_map(|severity| label.strip_prefix(severity))
                .unwrap_or(label);
            label == name || label.starts_with(&format!("{name}, "))
        };
        output
            .platform_output
            .accesskit_update
            .expect("an accessibility tree")
            .nodes
            .into_iter()
            .find(|(_, node)| {
                node.role() != egui::accesskit::Role::CheckBox && node.label().is_some_and(names)
            })
            .map(|(_, node)| {
                let bounds = node.bounds().expect("the row is drawn");
                (
                    node.label().unwrap_or_default().to_owned(),
                    node.description().unwrap_or_default().to_owned(),
                    Rect::from_min_max(
                        pos2(bounds.x0 as f32, bounds.y0 as f32),
                        pos2(bounds.x1 as f32, bounds.y1 as f32),
                    ),
                )
            })
            .unwrap_or_else(|| panic!("a row named {name}"))
    }

    /// What the row naming `name` says, its report and its problem's
    /// severity included.
    fn says(&mut self, name: &str) -> String {
        self.read_row(name).0
    }

    /// The second line of the row naming `name`.
    fn detail(&mut self, name: &str) -> String {
        self.read_row(name).1
    }

    /// The revision of the test `id` as the list reads it.
    fn revision_of(&self, id: SimulationPlanId) -> crate::product::ObjectRevision {
        let setup = &self.harness.model.sim_setup;
        match setup.stable_analysis_plan() {
            Ok(plan) if plan.id() == id => plan.revision(),
            _ => setup
                .inactive_plans()
                .iter()
                .find(|plan| plan.id() == id)
                .map(|plan| plan.revision())
                .expect("the test is kept"),
        }
    }

    /// A check of the test `id` as it stands, which found one blocker, read
    /// by the list on the next frame.
    fn check_finds_one(&mut self, id: SimulationPlanId) {
        self.report = Some(crate::state::PreflightReport {
            simulation_plan_id: Some(id),
            simulation_plan_revision: Some(self.revision_of(id)),
            blockers: vec![crate::state::PreflightIssue {
                check: "Outputs".to_owned(),
                headline: None,
                observed: "An output names a node the design does not hold.".to_owned(),
                required: Some("Name in each output a node or part the design holds".to_owned()),
                remediation: crate::state::PreflightRemediation::SavedOutput { name: None },
            }],
            ..crate::state::PreflightReport::retained_for_test(0)
        });
        self.frame(Vec::new());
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

/// A reference is a run of its own test, so a copy has none, and the status
/// bar says so where the test copied has one.
#[test]
fn duplicating_a_test_says_that_the_copy_has_no_reference_run() {
    let mut driver = Driver::new();
    driver.menu("ota_ac", "Duplicate");
    assert_eq!(driver.prompt(), None, "ota_ac has no reference run");

    let source = driver.id_of("ota_ac");
    let run = run_of(source, 3);
    let content = &mut driver.harness.model.workspace.content;
    content
        .plan_data_mut(source)
        .unwrap()
        .regression_baseline_run = Some(run.run_id);
    driver.harness.model.simulation.retained.runs.push(run);
    driver.menu("ota_ac", "Duplicate");
    let copy = driver.id_of("ota_ac copy 2");
    let content = &driver.harness.model.workspace.content;
    assert_eq!(
        content.plan_data(copy).unwrap().regression_baseline_run,
        None
    );
    assert_eq!(
        driver.prompt().as_deref(),
        Some("ota_ac copy 2 has no reference run; choose one in Verify after it has run.")
    );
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

/// Each row says under its name what its test runs, in its order and by the
/// Analyses page's names, then how it runs in the run chip's words: an open
/// test from its working setup, a test put away from what it keeps.
#[test]
fn each_row_says_under_its_name_what_its_test_runs_and_how() {
    use crate::simulation::plan::AnalysisKind;
    use crate::workbench::surfaces::simulate::lifecycle::insert_analysis_instance;
    use rspice_simulation_contract::run_set::RunMode;

    let mut driver = Driver::new();
    driver.add("bias");
    assert_eq!(driver.open(), "bias", "a new test opens");
    assert_eq!(
        driver.detail("bias"),
        "Transient \u{b7} Single run",
        "a new test runs a transient"
    );

    insert_analysis_instance(&mut driver.harness.cx(), AnalysisKind::Ac)
        .expect("the analysis is added");
    assert_eq!(driver.detail("bias"), "Transient, AC \u{b7} Single run");

    let run_set = &mut driver.harness.model.sim_setup.run_set;
    run_set.mode = RunMode::MonteCarlo;
    run_set.monte_carlo.trials = 200;
    assert_eq!(
        driver.detail("bias"),
        "Transient, AC \u{b7} Monte Carlo, 200 trials"
    );

    // Put away, the test is read from what it keeps.
    driver.click("ota_ac", Modifiers::default());
    assert_eq!(driver.open(), "ota_ac");
    assert_eq!(
        driver.detail("bias"),
        "Transient, AC \u{b7} Monte Carlo, 200 trials"
    );

    // The row is two lines tall.
    let row = driver.read_row("bias").2;
    let t = crate::ui::tokens::Tokens::get(&driver.ctx);
    assert_eq!(
        row.height(),
        crate::ui::widgets::list_row_height(&t, true),
        "{row:?}"
    );

    // A test that runs nothing says so.
    driver.click("bias", Modifiers::default());
    let plan = driver
        .harness
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the open test");
    let analyses: Vec<_> = plan
        .instances()
        .iter()
        .map(|analysis| analysis.id())
        .collect();
    for id in analyses {
        plan.remove(id, Vec::new())
            .expect("the analysis is removed");
    }
    assert_eq!(
        driver.detail("bias"),
        "No analyses \u{b7} Monte Carlo, 200 trials"
    );
}

/// Where the project has several drawings, a row says which its test
/// simulates; one whose drawing has gone says that instead, marked as a
/// failure, and hovering it says why the test does not run.
#[test]
fn a_row_names_the_cell_its_test_simulates_where_there_are_several() {
    use super::super::plan_configuration::{commit_simulated_cell, tests::draw_bench};
    use rspice_simulation_contract::run_set::RunMode;

    let mut driver = Driver::new();
    driver.add("bias");
    let top = driver.harness.model.plan_root_reference().cell;
    let bench = draw_bench(&mut driver.harness.model);
    assert_eq!(driver.detail("bias"), format!("{top} \u{b7} Transient"));

    commit_simulated_cell(&mut driver.harness.cx(), Some(bench.clone()))
        .expect("the test takes the cell");
    assert_eq!(driver.detail("bias"), "bench \u{b7} Transient");
    assert!(
        driver
            .detail("ota_ac")
            .starts_with(&format!("{top} \u{b7} "))
    );
    let run_set = &mut driver.harness.model.sim_setup.run_set;
    run_set.mode = RunMode::MonteCarlo;
    run_set.monte_carlo.trials = 200;
    assert_eq!(
        driver.detail("bias"),
        "bench \u{b7} Transient \u{b7} Monte Carlo, 200 trials"
    );

    driver
        .harness
        .model
        .workspace
        .content
        .schematic_buffers
        .remove(&bench.key());
    assert_eq!(driver.detail("bias"), "bench is no longer in the project");
    assert!(driver.says("bias").starts_with("Error: "));
}

/// A row's right end says the first of these that holds: its test runs,
/// with how far the run has got; it waits to run; the last check found
/// something in it; it has run. A test with none of them says nothing there.
#[test]
fn a_rows_right_end_says_running_then_queued_then_problems_then_its_last_run() {
    let mut driver = Driver::new();
    for name in ["running", "waiting", "found", "ran", "fresh"] {
        driver.add(name);
    }
    driver.click("ota_ac", Modifiers::default());
    let id = |driver: &Driver, name: &str| driver.id_of(name);
    let (running, waiting, found, ran) = (
        id(&driver, "running"),
        id(&driver, "waiting"),
        id(&driver, "found"),
        id(&driver, "ran"),
    );
    // Every test but the fresh one has run, and the check found something
    // in each of the first three.
    let runs = &mut driver.harness.model.simulation.retained.runs;
    runs.push(run_of(waiting, 2));
    runs.push(run_of(found, 3));
    runs.push(run_of(ran, 4));
    runs.push(run_of(running, 5));
    for test in [running, waiting, found] {
        driver.check_finds_one(test);
    }
    driver.report = None;
    assert_eq!(driver.says("running"), "Error: running, 1 problem");

    // The running test's run goes, eight tasks of twenty-one in; the
    // waiting one's waits behind it.
    let simulation = &mut driver.harness.model.simulation;
    let at = simulation
        .retained
        .runs
        .iter()
        .position(|run| run.id == 5)
        .expect("the running test's run is kept");
    simulation.execution.is_running = true;
    simulation.place_shown_run(Some(at));
    simulation.execution.task_progress = Some(crate::state::TaskProgress {
        task: 8,
        tasks: 21,
        analysis: "dc1".to_owned(),
        point: None,
        left: None,
    });
    simulation.execution.queued_tests = vec![waiting];

    assert_eq!(driver.says("running"), "running, Running \u{b7} 8/21");
    assert_eq!(driver.says("waiting"), "waiting, Queued");
    assert_eq!(driver.says("found"), "Error: found, 1 problem");
    assert_eq!(driver.says("ran"), "ran, Run 4");
    assert_eq!(driver.says("fresh"), "fresh");

    // A run that reports no progress is running all the same.
    driver.harness.model.simulation.execution.task_progress = None;
    assert_eq!(driver.says("running"), "running, Running");

    // Once the run ends and nothing waits, each says what the check found.
    let execution = &mut driver.harness.model.simulation.execution;
    execution.is_running = false;
    execution.queued_tests.clear();
    assert_eq!(driver.says("running"), "Error: running, 1 problem");
    assert_eq!(driver.says("waiting"), "Error: waiting, 1 problem");
}

/// A test whose run does not meet a limit says that it fails; one whose run
/// was cut short of deciding it says that, and carries no failure's mark.
#[test]
fn a_row_tells_a_limit_that_fails_from_one_that_is_not_decided() {
    let unmet = |failing, undecided| {
        last_run_words(
            1,
            Some(UnmetSpecifications {
                failing,
                undecided,
                of: 3,
            }),
        )
    };
    assert_eq!(last_run_words(1, None), ("Run 1".to_owned(), None));
    assert_eq!(
        unmet(1, 1),
        ("Run 1 \u{b7} Fail".to_owned(), Some(Problem::Failure))
    );
    assert_eq!(
        unmet(0, 1),
        (
            "Run 1 \u{b7} Not decided".to_owned(),
            Some(Problem::Warning)
        )
    );
}

/// What a check found belongs to the project it read: a test of the next
/// project opens without it, though it has the same identity and revision.
#[test]
fn another_project_opens_without_the_marks_of_the_last_one() {
    let mut driver = Driver::new();
    let test = driver.open_id();
    driver.check_finds_one(test);
    driver.report = None;
    assert_eq!(driver.says("ota_ac"), "Error: ota_ac, 1 problem");
    driver.harness.state.on_project_changed();
    assert_eq!(driver.says("ota_ac"), "ota_ac");
}
