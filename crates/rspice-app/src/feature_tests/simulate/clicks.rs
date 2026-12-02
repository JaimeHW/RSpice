//! What a click on this surface actually does.
//!
//! Every other test module here judges what the studio *says*: a route is
//! rendered and the text it painted is read back. That leaves the whole of
//! each control's handler unexercised, and the tests that do reach a command
//! call it directly — which proves the command works and says nothing about
//! whether anything on screen reaches it. A control bound to the wrong
//! command, or to none, passes all of them.
//!
//! So these press the pointer. Each case renders the studio until its layout
//! settles, finds the control by the announcement it publishes to AccessKit —
//! the same string a screen reader is given, so a control that reaches nobody
//! cannot be clicked here either — and presses in the middle of the rectangle
//! that announcement was published with.
//!
//! What each case asserts is the state transition, not that a handler ran: a
//! click on a stack row's switch has to leave the plan holding that change
//! *and* a receipt recording it, because the two together are what
//! `apply_analysis_action` is for.

use super::stage::show_on_stage;
use super::workflow_dialogs;
use egui::vec2;
use rspice_app_simulate::workbench::surfaces::simulate::catalog::ANALYSIS_CATALOG_SEARCH_LABEL;

use crate::workbench::RSpiceApp;
use rspice_app_state::state::SimulationPage;
use rspice_app_state::workbench::workspace::Workspace;

/// A control as its accessibility tree published it: what it announces, and
/// where it is.
type Control = (String, egui::Rect);

/// A press and a release at one point, which is what egui reads as a click.
fn click_events(at: egui::Pos2) -> Vec<egui::Event> {
    vec![
        egui::Event::PointerMoved(at),
        egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        },
        egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        },
    ]
}

/// A studio held open across several clicks on one route.
///
/// It owns the application rather than borrowing one per call: the whole point
/// of a click test is that the frame before the press and the frame that
/// dispatches it are the same session, and a handle that took `&mut RSpiceApp`
/// at every step would be four more places able to mutate every subsystem for
/// the sake of a helper.
struct Studio {
    ctx: egui::Context,
    app: RSpiceApp,
    controls: Vec<Control>,
    size: (f32, f32),
    shell: bool,
    /// Whether the last pass asked for the next one straight away.
    repaint_now: bool,
}

impl Studio {
    /// Open `page` and settle its layout.
    fn open(app: RSpiceApp, page: SimulationPage, size: (f32, f32)) -> Self {
        Self::opened(app, page, size, false)
    }

    /// Open `page` inside the shell the frame puts around it: the navigator
    /// dock on one side, and the overlay host that draws the plan dialogs.
    ///
    /// Opt-in, and not because the dock is expensive. Drawing an overlay in the
    /// same pass as the synthetic click that opened it lets the modal read that
    /// click as a dismissal — its press and its release arrive in one frame
    /// here, which is not how a pointer behaves — so a case that only wants to
    /// press something on the surface is better off without it. The cases that
    /// need it are the ones about a control on one surface opening a window
    /// hosted by another, which is precisely what cannot be checked otherwise.
    fn open_with_shell(app: RSpiceApp, page: SimulationPage, size: (f32, f32)) -> Self {
        Self::opened(app, page, size, true)
    }

    fn opened(mut app: RSpiceApp, page: SimulationPage, size: (f32, f32), shell: bool) -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        if shell {
            // The navigator draws the tree of whichever workspace is active, so
            // a studio shown beside it has to actually be the active one.
            app.state
                .workbench
                .activate(rspice_app_state::workbench::workspace::Workspace::Simulate);
        }
        app.state.simulate.simulation_page = page;
        let mut studio = Self {
            ctx,
            app,
            controls: Vec::new(),
            size,
            shell,
            repaint_now: false,
        };
        // Twice: the first pass builds the font set and the second lays out
        // against it, and a rectangle measured before the fonts exist is not
        // the rectangle the control ends up in.
        studio.pass(Vec::new());
        studio.pass(Vec::new());
        studio
    }

    /// One rendered pass, and the controls it published.
    fn pass(&mut self, events: Vec<egui::Event>) {
        use rspice_app_workbench::workbench::layout::LayoutSpec;

        let app = &mut self.app;
        let shell = self.shell;
        let size = self.size;
        let output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(size.0, size.1),
                )),
                events,
                ..egui::RawInput::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |root| {
                        if shell {
                            // The shell's own dock, resolved the way the shell
                            // resolves it, so the panel this presses is the
                            // panel the product draws.
                            let layout = LayoutSpec::resolve(size.0, size.1, &app.state.workbench);
                            rspice_app_workbench::workbench::docks::show_navigator(
                                root, app, layout,
                            );
                        }
                        show_on_stage(root, app);
                    });
                if shell {
                    // Where the plan dialogs and the analysis catalogue are
                    // actually drawn. A harness that ran only the surface could
                    // press the control that opens one and see nothing appear,
                    // which is the defect these cases exist to hold shut.
                    workflow_dialogs::show_workflow_dialogs_on_stage(ctx, app);
                }
            },
        );
        self.repaint_now = output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .is_some_and(|viewport| viewport.repaint_delay.is_zero());
        self.controls = output
            .platform_output
            .accesskit_update
            .map(|update| {
                update
                    .nodes
                    .iter()
                    .filter_map(|(_, node)| {
                        let label = node.label()?.to_owned();
                        let bounds = node.bounds()?;
                        Some((
                            label,
                            egui::Rect::from_min_max(
                                egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                                egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                            ),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
    }

    /// Click the one control whose announcement satisfies `matches`, then
    /// settle the frame the click produced.
    ///
    /// An ambiguous match is refused rather than resolved by taking the first:
    /// two controls answering one description means the test is not saying
    /// which of them it pressed.
    fn click(&mut self, matches: impl Fn(&str) -> bool) {
        let hits = self
            .controls
            .iter()
            .filter(|(label, _)| matches(label))
            .collect::<Vec<_>>();
        assert_eq!(
            hits.len(),
            1,
            "expected exactly one matching control, found {}; the route announces: {:#?}",
            hits.len(),
            self.controls
                .iter()
                .map(|(label, _)| label.as_str())
                .collect::<Vec<_>>()
        );
        let at = hits[0].1.center();
        self.pass(click_events(at));
        self.pass(Vec::new());
    }

    /// Whether the route currently announces a control matching `matches`.
    fn announces(&self, matches: impl Fn(&str) -> bool) -> bool {
        self.controls.iter().any(|(label, _)| matches(label))
    }

    /// Press and release `key` with `modifiers` on whatever holds the
    /// keyboard, then settle the frame it produced.
    fn press(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
        let event = |pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        };
        self.pass(vec![event(true), event(false)]);
        self.pass(Vec::new());
    }

    /// Send `events` as one frame's input, then settle the frame after.
    fn send(&mut self, events: Vec<egui::Event>) {
        self.pass(events);
        self.pass(Vec::new());
    }
}

/// The desktop size these routes are laid out at.
const DESKTOP: (f32, f32) = (1280.0, 1400.0);

/// Wide enough that the navigator dock and the surface beside it both lay out
/// at their desktop widths rather than at their stacked breakpoints.
const DESKTOP_WITH_SHELL: (f32, f32) = (1600.0, 1400.0);

// ----------------------------------------------------------------- stack rows

/// Selecting an analysis and enabling one are two different clicks on one row.
///
/// The row is a hit target with a second one inside it, so neither can be
/// judged by "the row was clicked". One writes the surface's selection; the
/// other commits to the plan *and* records what it did — and a row that sent
/// one where it meant the other would still look like it worked.
#[test]
fn a_click_on_a_list_row_selects_it_and_a_click_on_its_box_enables_it() {
    let mut app = RSpiceApp::test_instance();
    let (first, second) = {
        let plan = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan_mut()
            .expect("the test instance has a stable plan");
        // Two rows, so selecting one and enabling one can be told apart. A
        // second transient needs no prerequisite of its own, which keeps this
        // fixture about the stack rather than about dependency binding.
        while plan.instances().len() < 2 {
            plan.insert(rspice_app_state::simulation::plan::AnalysisKind::Transient)
                .expect("a transient inserts");
        }
        let rows = plan
            .instances()
            .iter()
            .map(|instance| (instance.id(), instance.enabled()))
            .collect::<Vec<_>>();
        // Named, so its row is found by what a reader hears, not by an id.
        plan.set_instance_name(rows[1].0, "Second row")
            .expect("the second row takes a name");
        (rows[0], rows[1])
    };
    app.state.simulate.active_analysis_instance = Some(first.0);

    let mut studio = Studio::open(app, SimulationPage::Analyses, DESKTOP);
    studio.click(|label| label.starts_with("Analysis: Second row,"));
    assert_eq!(
        studio.app.state.simulate.active_analysis_instance,
        Some(second.0),
        "a click on the row selects that analysis"
    );
    assert_eq!(
        studio
            .app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("plan")
            .instance(second.0)
            .expect("instance")
            .enabled(),
        second.1,
        "and selecting a row must not also enable or disable it"
    );

    let plan_records = |app: &RSpiceApp| {
        app.state
            .model
            .log_buffer
            .entries()
            .filter(|entry| entry.source == rspice_app_state::diagnostics::LogSource::Plan)
            .count()
    };
    let receipts_before = plan_records(&studio.app);
    studio.click(|label| label == "Second row");
    assert_eq!(
        studio
            .app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("plan")
            .instance(second.0)
            .expect("instance")
            .enabled(),
        !second.1,
        "a click on the box moves the plan"
    );
    assert!(
        plan_records(&studio.app) > receipts_before,
        "and the change is recorded"
    );
}

// --------------------------------------------------------------- output rows

/// An output the reader adds is plotted; its row's Plot tick keeps it for the data browser
/// instead, and a second click plots it again. The choice is the plan's, saved with the
/// project, so the click has to land in the plan and not only on the row.
#[test]
fn an_output_rows_plot_switch_decides_whether_the_plan_plots_it() {
    use rspice_app_simulate::workbench::surfaces::simulate::fixtures::plan_id;
    use rspice_app_state::state::{
        SavedOutput, SavedOutputCompatibility, SavedOutputDisplayIntent,
    };

    let mut app = RSpiceApp::test_instance();
    let plan = plan_id(&app.state.model);
    let output = SavedOutput::new(
        "vout",
        "V(out)",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .expect("valid saved output");
    assert_eq!(output.display_intent, SavedOutputDisplayIntent::Plot);
    app.state
        .model
        .workspace
        .content
        .add_saved_output(plan, output)
        .expect("the plan accepts it");
    let intent = |app: &RSpiceApp| {
        app.state
            .model
            .workspace
            .content
            .plan_data(plan)
            .and_then(|payload| {
                payload
                    .saved_outputs
                    .first()
                    .map(|output| output.display_intent)
            })
    };

    let mut studio = Studio::open(app, SimulationPage::Outputs, DESKTOP);
    // The column's head is named Plot too; the row's tick is the one below it.
    let tick = |studio: &Studio| {
        studio
            .controls
            .iter()
            .filter(|(label, _)| label == "Plot")
            .map(|(_, rect)| rect.center())
            .max_by(|a, b| a.y.total_cmp(&b.y))
            .expect("the row's Plot tick is drawn")
    };
    let at = tick(&studio);
    studio.pass(click_events(at));
    studio.pass(Vec::new());
    assert_eq!(
        intent(&studio.app),
        Some(SavedOutputDisplayIntent::DataBrowserOnly)
    );
    let at = tick(&studio);
    studio.pass(click_events(at));
    studio.pass(Vec::new());
    assert_eq!(intent(&studio.app), Some(SavedOutputDisplayIntent::Plot));
}

// ------------------------------------------------------------- run-set toolbar

/// A run-set edit is a step of the setup's one Undo.
///
/// The page has no history controls of its own: Edit > Undo on it takes back
/// the edit, as on every Simulate page, and Redo makes it again.
#[test]
fn a_run_set_edit_undoes_from_edit_undo() {
    use rspice_app_simulate::workbench::surfaces::simulate::page_runset::commit;
    use rspice_app_workbench::workbench::framework::command_registry::ids;
    use rspice_simulation_contract::run_set::{RunSetAction, RunSetDimensionKind};

    let mut app = RSpiceApp::test_instance();
    let axis = app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Temperature)
        .expect("the default run set declares a temperature axis")
        .id
        .clone();
    let declared = |app: &RSpiceApp| {
        app.state
            .model
            .sim_setup
            .run_set
            .declared_temperatures_celsius(app.state.model.sim_setup.reference_pvt)
    };
    let authored = declared(&app).expect("the default axis is a list of temperatures");
    commit(
        &mut crate::workbench::features::cx(&mut app),
        RunSetAction::SetValues {
            id: axis,
            text: "-55\n27\n150".to_owned(),
        },
    );
    assert_eq!(declared(&app), Some(vec![-55.0, 27.0, 150.0]));

    let mut studio = Studio::open(app, SimulationPage::RunSet, DESKTOP);
    studio.app.state.workbench.activate(Workspace::Simulate);
    assert!(
        !studio.announces(|announced| announced == "Undo" || announced == "Redo"),
        "the page keeps no history controls of its own"
    );
    studio.app.execute_command_key(ids::UNDO);
    assert_eq!(
        declared(&studio.app),
        Some(authored.clone()),
        "Undo restores the declaration the edit replaced"
    );
    studio.app.execute_command_key(ids::REDO);
    assert_eq!(
        declared(&studio.app),
        Some(vec![-55.0, 27.0, 150.0]),
        "and Redo puts it back"
    );
}

// ------------------------------------------------------------ analysis list

/// The ids of the open test's analyses, in plan order.
fn plan_ids(app: &RSpiceApp) -> Vec<rspice_app_state::product::AnalysisInstanceId> {
    app.state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("plan")
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect()
}

/// A test instance whose plan holds two transients, the second named
/// "Second row" and selected.
fn two_row_list() -> RSpiceApp {
    use rspice_app_state::simulation::plan::AnalysisKind;

    let mut app = RSpiceApp::test_instance();
    let selected = {
        let plan = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan_mut()
            .expect("the test instance has a stable plan");
        while plan.instances().len() < 2 {
            plan.insert(AnalysisKind::Transient)
                .expect("a transient inserts");
        }
        let second = plan.instances()[1].id();
        plan.set_instance_name(second, "Second row")
            .expect("the second row takes a name");
        second
    };
    app.state.simulate.active_analysis_instance = Some(selected);
    app
}

/// The page bar's Duplicate and Remove act on the list's selection, and no
/// control moves an analysis up or down the plan or opens a dialog to name
/// it: the plan orders the run, and a name is typed on its row.
#[test]
fn the_page_bar_duplicates_and_removes_the_selected_analysis() {
    let app = two_row_list();
    let selected = app
        .state
        .simulate
        .active_analysis_instance
        .expect("the fixture selects a row");
    let before = plan_ids(&app);
    let mut studio = Studio::open(app, SimulationPage::Analyses, DESKTOP);
    for gone in ["Earlier", "Later", "Clone", "Validate", "Name\u{2026}"] {
        assert!(
            !studio.announces(|label| label == gone),
            "the page offers no {gone:?}"
        );
    }

    studio.click(|label| label == "Duplicate");
    let copy = studio
        .app
        .state
        .simulate
        .active_analysis_instance
        .expect("the copy is selected");
    assert_eq!(plan_ids(&studio.app).len(), before.len() + 1);
    assert!(!before.contains(&copy), "the selection moves to the copy");
    assert_ne!(copy, selected);

    studio.click(|label| label == "Remove");
    assert_eq!(
        plan_ids(&studio.app),
        before,
        "Remove takes the selected analysis, and only it"
    );
}

/// F2 opens the selected row's name for typing in place, and Enter names the
/// analysis; Delete removes the selected rows.
#[test]
fn a_row_is_renamed_in_place_and_deleted_from_the_keyboard() {
    let app = two_row_list();
    let selected = app
        .state
        .simulate
        .active_analysis_instance
        .expect("the fixture selects a row");
    let mut studio = Studio::open(app, SimulationPage::Analyses, DESKTOP);
    let name = |app: &RSpiceApp| {
        app.state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("plan")
            .instance(selected)
            .expect("the analysis")
            .display_name()
            .to_owned()
    };
    // A click on a row gives the list the keyboard.
    studio.click(|label| label.starts_with("Analysis: Second row,"));
    studio.press(egui::Key::F2, egui::Modifiers::NONE);
    studio.press(egui::Key::A, egui::Modifiers::COMMAND);
    studio.send(vec![egui::Event::Text("Loop gain".to_owned())]);
    studio.press(egui::Key::Enter, egui::Modifiers::NONE);
    assert_eq!(name(&studio.app), "Loop gain", "Enter names the analysis");

    let before = plan_ids(&studio.app);
    studio.click(|label| label.starts_with("Analysis: Loop gain,"));
    studio.press(egui::Key::Delete, egui::Modifiers::NONE);
    let after = plan_ids(&studio.app);
    assert_eq!(
        after.len(),
        before.len() - 1,
        "Delete removes the selected row"
    );
    assert!(!after.contains(&selected));
}

/// Copy on one test's list and Paste on another's adds the copied analysis,
/// with its name, to the second test.
#[test]
fn an_analysis_copied_in_one_test_pastes_into_another() {
    let app = two_row_list();
    let mut studio = Studio::open(app, SimulationPage::Analyses, DESKTOP);
    studio.click(|label| label.starts_with("Analysis: Second row,"));
    studio.send(vec![egui::Event::Copy]);

    let other = studio
        .app
        .state
        .model
        .sim_setup
        .create_plan("Other test")
        .expect("a second test is created");
    studio
        .app
        .state
        .model
        .sim_setup
        .activate_plan(other)
        .expect("the second test opens");
    studio.send(Vec::new());
    let before = plan_ids(&studio.app);
    studio.send(vec![egui::Event::Paste("Second row".to_owned())]);
    let plan = studio
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("plan");
    assert_eq!(plan.id(), other, "the paste lands in the open test");
    assert_eq!(plan.instances().len(), before.len() + 1);
    assert_eq!(
        plan.instances()
            .last()
            .expect("the pasted analysis")
            .display_name(),
        "Second row",
        "the pasted analysis keeps its name in the other test"
    );
}

// ------------------------------------------------------- the analysis catalogue

/// Adding an analysis from a route that is not the one it lands on.
///
/// Add analysis… is offered on every route, by the menu, the palette and the
/// run chip, and the catalogue it arms was drawn by the Analyses rail — so on
/// the other routes the command set `palette_open` with nothing to render it. That flag is a term of
/// `AppState::application_modal_open`, which gates the whole shortcut
/// dispatcher, so a reader who pressed it from Solver lost every keyboard
/// shortcut in the application and had no painted modal to press Escape on.
///
/// Both halves are asserted here, because either alone would pass over the
/// defect: that the press paints the catalogue, and that choosing from it
/// leaves the plan holding the instance, the reader on the route that edits
/// it, and no modal claim standing behind them.
#[test]
fn adding_an_analysis_from_another_route_opens_the_catalogue_and_lands_on_the_new_instance() {
    use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;

    let app = RSpiceApp::test_instance();
    let before = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the test instance has a stable plan")
        .instances()
        .len();

    let mut studio = Studio::open_with_shell(app, SimulationPage::Solver, DESKTOP_WITH_SHELL);
    assert!(
        !studio.announces(|label| label == ANALYSIS_CATALOG_SEARCH_LABEL),
        "nothing is open before the press"
    );

    // As the menu raises it, from the Solver route.
    studio
        .app
        .execute_command_key(SimulateCommand::AddAnalysis.key());
    studio.pass(Vec::new());
    studio.pass(Vec::new());
    assert!(
        studio.app.state.model.sim_setup.session.palette_open,
        "the press arms the catalogue"
    );
    assert!(
        studio.announces(|label| label == ANALYSIS_CATALOG_SEARCH_LABEL),
        "and the frame draws it, from the Solver route it was pressed on"
    );

    studio.click(|label| label.starts_with("Analysis: Transient,"));
    studio.click(|label| label == "Add");
    let plan = studio
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the plan still resolves");
    assert_eq!(
        plan.instances().len(),
        before + 1,
        "the row commits the insert"
    );
    let added = studio
        .app
        .state
        .simulate
        .active_analysis_instance
        .expect("the insert selects what it added");
    assert!(
        plan.instance(added).is_some(),
        "and the selection names an instance the plan holds"
    );
    assert_eq!(
        studio.app.state.simulate.simulation_page,
        SimulationPage::Analyses,
        "the reader lands on the one route that can configure it"
    );
    assert!(
        !studio.app.state.model.sim_setup.session.palette_open,
        "the catalogue closes behind the choice"
    );
    assert!(
        !studio.app.state.application_modal_open(),
        "and nothing is left claiming exclusive keyboard intent"
    );
}

// --------------------------------------------- the Solver ledger's own hop

/// The switch an operating point's continuation aid is drawn as commits.
///
/// A flag is the one option field whose control carries no text, so nothing
/// about its value is readable from the plan until the press has gone through:
/// the switch has to reach `write_numeric_record` and the plan transaction
/// behind it, and a switch bound to nothing would render, announce itself and
/// pass every other gate this crate has.
///
/// Pressed on a DC sweep, because that is the kind whose form offers the ramps
/// as switches: an operating point's form carries the homotopy chooser, and a
/// switch beside it would be that chooser said twice.
#[test]
fn a_click_on_an_option_switch_authors_the_override_it_states() {
    use rspice_app_state::simulation::plan::{AnalysisKind, NumericOverrideOption};

    let mut app = RSpiceApp::test_instance();
    let sweep = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the test instance has a stable plan")
        .insert(AnalysisKind::DcSweep)
        .map(|(id, _)| id)
        .expect("a DC sweep inserts");
    app.state.simulate.active_analysis_instance = Some(sweep);
    super::accessibility::open_every_option_section(&mut app);
    let label = NumericOverrideOption::GminStepping.label();

    // Tall enough that the option fields, which sit under the analysis's own
    // parameters at the bottom of a long form, are inside the surface's own
    // scroll viewport: a control below the fold still publishes its rectangle,
    // and a press aimed at that rectangle lands outside the clip.
    let mut studio = Studio::open(app, SimulationPage::Analyses, (1280.0, 4000.0));
    assert!(
        studio.announces(|announced| announced == label),
        "the DC sweep offers every ramp its own solve may take as a field"
    );
    studio.click(|announced| announced == label);

    let authored = studio
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the plan survives the press")
        .instance(sweep)
        .and_then(|target| target.numeric_override())
        .and_then(|record| record.value(NumericOverrideOption::GminStepping));
    assert_eq!(
        authored.as_deref(),
        Some("off"),
        "the switch authored the setting it now shows; the plan's own is on"
    );
}

/// An analysis's advanced options start folded under their section bands,
/// each band saying what it holds. A press on a band opens it, and it stays
/// open on the next analysis that has the same section.
#[test]
fn advanced_option_sections_open_on_a_press_and_stay_open() {
    use rspice_app_state::simulation::plan::{AnalysisKind, NumericOverrideOption};

    let mut app = RSpiceApp::test_instance();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the test instance has a stable plan");
    let first = plan.insert(AnalysisKind::Transient).expect("a transient").0;
    let second = plan.insert(AnalysisKind::Transient).expect("a transient").0;
    app.state.simulate.active_analysis_instance = Some(first);
    let charge = NumericOverrideOption::Chgtol.label();
    let band = |label: &str| label.starts_with("Integration, ");

    let mut studio = Studio::open(app, SimulationPage::Analyses, (1280.0, 4000.0));
    assert!(
        studio.announces(|label| label == "Integration, TRAP \u{00b7} defaults"),
        "the closed band says the method and that nothing is changed"
    );
    assert!(
        !studio.announces(|label| label == charge),
        "a closed section draws none of its fields"
    );
    studio.click(band);
    assert!(
        studio.announces(|label| label == charge),
        "the band opened its section"
    );

    studio.app.state.simulate.active_analysis_instance = Some(second);
    studio.send(Vec::new());
    assert!(
        studio.announces(|label| label == charge),
        "the section stays open on the next analysis that has it"
    );
    studio.click(band);
    assert!(
        !studio.announces(|label| label == charge),
        "a second press folds it again"
    );
}

// ------------------------------------------------------------- excitations

/// A source row's re-adoption, pressed on Simulate's bar with the row
/// selected, runs in the frame it is pressed. The press asks for the next
/// frame straight away, and that frame's row offers what the re-adopted
/// instance offers: its definition and its editor, and no re-adoption,
/// because it holds the library's revision again.
///
/// This harness draws the Simulate surface on every pass; in the product the
/// reveal that comes with the re-adoption takes the reader to the design.
#[test]
fn a_readoption_is_drawn_by_the_frame_after_the_press() {
    use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;
    use rspice_app_state::state::stimulus_library::draft::DefinitionDraft;
    use rspice_app_state::state::stimulus_library::now_unix_ms;
    use rspice_app_state::state::{ComponentType, Point};

    let mut app = RSpiceApp::test_instance();
    let model = &mut app.state.model;
    let mut definition =
        StimulusDefinition::new("sensor_drive", ComponentType::VoltageSourceSin, now_unix_ms)
            .expect("a definition");
    definition.value = "0".to_owned();
    definition.params = "va=1 freq=1k".to_owned();
    let id = model
        .schematic
        .add_component(ComponentType::VoltageSourceSin, Point::new(400, 400));
    let source = model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the source just placed");
    source.name = "VSENSE".to_owned();
    definition.adopt_onto(source).expect("adopt");
    let library = &mut model.workspace.content.stimulus_library;
    library.insert(definition).expect("insert");
    let mut draft = DefinitionDraft::new(library.get("sensor_drive").expect("held").clone());
    draft.edit(|working| working.params = "va=1 freq=2k".to_owned());
    library.apply(&mut draft, now_unix_ms);

    let mut studio = Studio::open(app, SimulationPage::Excitations, DESKTOP);
    studio.app.state.workbench.activate(Workspace::Simulate);
    // The row is the widest control that announces the reference.
    let row = studio
        .controls
        .iter()
        .filter(|(label, _)| label.contains("VSENSE"))
        .map(|(_, rect)| *rect)
        .max_by(|a, b| a.width().total_cmp(&b.width()))
        .expect("the source's row")
        .left_center()
        + vec2(24.0, 0.0);
    studio.send(click_events(row));
    let at = studio
        .controls
        .iter()
        .find(|(label, _)| label == "Re-adopt r2")
        .map(|(_, rect)| rect.center())
        .expect("the bar offers the selected source's re-adoption");

    studio.pass(click_events(at));

    assert!(
        studio.repaint_now,
        "the press that re-adopted asks for the next frame"
    );
    let params = studio
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .map(|component| component.params.clone())
        .expect("the source");
    assert!(params.contains("freq=2k"), "{params}");
    assert_eq!(
        studio.app.state.prompt_text(),
        Some("VSENSE re-adopted sensor_drive r2; its card is the library's again.")
    );

    studio.pass(Vec::new());
    // The row's right-click menu, which lists only what the row offers,
    // stands below the bar: its entries are the ones under the press.
    let right = |pressed| egui::Event::PointerButton {
        pos: row,
        button: egui::PointerButton::Secondary,
        pressed,
        modifiers: egui::Modifiers::default(),
    };
    studio.send(vec![
        egui::Event::PointerMoved(row),
        right(true),
        right(false),
    ]);
    let in_menu = |studio: &Studio, matches: &dyn Fn(&str) -> bool| {
        studio
            .controls
            .iter()
            .any(|(label, rect)| matches(label) && rect.top() >= row.y - 1.0)
    };
    assert!(
        in_menu(&studio, &|announced| announced == "Open in Stimulus Library"),
        "the next frame's row still offers the definition it adopted"
    );
    assert!(
        !in_menu(&studio, &|announced| announced.starts_with("Re-adopt")),
        "the next frame's row holds the library's revision, so it offers no re-adoption"
    );

    // The re-adoption changed the source on the sheet and revealed it there,
    // so Undo, pressed where the reveal took the reader, takes it back as the
    // design edit it is.
    assert_eq!(studio.app.state.workbench.workspace, Workspace::Design);
    studio.app.execute_command_key(
        rspice_app_workbench::workbench::framework::command_registry::ids::UNDO,
    );
    let params = studio
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .map(|component| component.params.clone())
        .expect("the source");
    assert!(
        params.contains("freq=1k"),
        "Undo restores the adopted card: {params}"
    );
}

/// A press on a source row selects it where it stands, and Simulate stays in
/// front. The row's menu shows the source on the schematic, selected, and so
/// does a double-click on the row. Simulate's bar acts on the selected row,
/// and on none while nothing is selected.
#[test]
fn a_pressed_source_row_is_selected_in_place_and_its_menu_and_a_double_click_show_it() {
    use rspice_app_state::state::{ComponentType, Point};

    let mut app = RSpiceApp::test_instance();
    let id = app
        .state
        .model
        .schematic
        .add_component(ComponentType::VoltageSourceSin, Point::new(400, 400));
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the source just placed")
        .name = "VSENSE".to_owned();
    app.state.model.schematic.session.editor.selection.clear();
    let mut studio = Studio::open(app, SimulationPage::Excitations, DESKTOP);
    studio.app.state.workbench.activate(Workspace::Simulate);
    studio.pass(Vec::new());
    // Nothing is selected yet, so the bar's verbs are greyed: a press on
    // one leaves Simulate in front and selects nothing on the drawing.
    let bar_show = |studio: &Studio| {
        studio
            .controls
            .iter()
            .filter(|(label, _)| label == "Show in schematic")
            .map(|(_, rect)| *rect)
            .min_by(|a, b| a.top().total_cmp(&b.top()))
            .expect("the bar's Show in schematic")
            .center()
    };
    let at = bar_show(&studio);
    studio.send(click_events(at));
    assert_eq!(studio.app.state.workbench.workspace, Workspace::Simulate);
    assert!(
        !studio
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(id),
        "a greyed verb acts on nothing"
    );
    // The row and its Reference cell both announce the reference; the row
    // is the wider of the two.
    let at = studio
        .controls
        .iter()
        .filter(|(label, _)| label.contains("VSENSE"))
        .map(|(_, rect)| *rect)
        .max_by(|a, b| a.width().total_cmp(&b.width()))
        .expect("the source's row")
        .left_center()
        + vec2(24.0, 0.0);
    let selected_here = |studio: &Studio| {
        studio
            .app
            .state
            .simulate
            .selected_stimulus
            .as_ref()
            .map(|(_, selected)| *selected)
            == Some(id)
    };
    let selected_on_sheet = |studio: &Studio| {
        studio
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(id)
    };

    studio.send(click_events(at));
    assert_eq!(studio.app.state.workbench.workspace, Workspace::Simulate);
    assert!(selected_here(&studio), "the press selected the row");
    assert!(
        !selected_on_sheet(&studio),
        "a press selects nothing on the drawing"
    );

    let right = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Secondary,
        pressed,
        modifiers: egui::Modifiers::default(),
    };
    studio.send(vec![
        egui::Event::PointerMoved(at),
        right(true),
        right(false),
    ]);
    assert_eq!(studio.app.state.workbench.workspace, Workspace::Simulate);
    // The bar offers the same verbs, so the menu's are the ones under the
    // press.
    let in_menu = |studio: &Studio, wanted: &str| {
        studio
            .controls
            .iter()
            .find(|(label, rect)| label == wanted && rect.top() >= at.y - 1.0)
            .map(|(_, rect)| rect.center())
    };
    assert!(
        in_menu(&studio, "Properties").is_some(),
        "the right-click opened the row's menu"
    );
    let show = in_menu(&studio, "Show in schematic").expect("the menu shows the source");
    studio.send(click_events(show));
    assert_eq!(studio.app.state.workbench.workspace, Workspace::Design);
    assert!(selected_on_sheet(&studio), "the menu selected the source");

    // The bar's verb acts on the selected row as the menu's does.
    studio.app.state.workbench.activate(Workspace::Simulate);
    studio
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .clear();
    studio.pass(Vec::new());
    studio.send(click_events(bar_show(&studio)));
    assert_eq!(studio.app.state.workbench.workspace, Workspace::Design);
    assert!(selected_on_sheet(&studio), "the bar selected the source");

    studio.app.state.workbench.activate(Workspace::Simulate);
    studio
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .clear();
    // Long enough after the menu's press that the two below are a double
    // click of their own, not the end of a triple click: each pass is a
    // sixtieth of a second.
    for _ in 0..60 {
        studio.pass(Vec::new());
    }
    studio.pass(click_events(at));
    studio.send(click_events(at));
    assert_eq!(studio.app.state.workbench.workspace, Workspace::Design);
    assert!(
        selected_on_sheet(&studio),
        "the double-click selected the source"
    );
}

/// Three analyses selected in the list are edited together: the editor
/// shows the fields they share, a value typed in one is written to all
/// three, and one Undo takes it back from all three.
#[test]
fn a_stop_typed_with_three_analyses_selected_is_written_to_all_three() {
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
    use rspice_app_workbench::workbench::framework::command_registry::ids;

    let mut app = RSpiceApp::test_instance();
    let chosen = {
        let plan = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan_mut()
            .expect("the test instance has a stable plan");
        [
            (AnalysisKind::Ac, "Band one"),
            (AnalysisKind::Noise, "Band two"),
            (AnalysisKind::Stb, "Band three"),
        ]
        .into_iter()
        .map(|(kind, name)| {
            let (id, _) = plan.insert(kind).expect("the kind inserts");
            plan.set_instance_name(id, name)
                .expect("the analysis takes a name");
            id
        })
        .collect::<Vec<_>>()
    };
    let stops = |app: &RSpiceApp| {
        let plan = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("plan");
        chosen
            .iter()
            .map(
                |id| match plan.instance(*id).expect("the analysis").draft() {
                    AnalysisDraft::Ac(setup) => setup.fstop.clone(),
                    AnalysisDraft::Noise(setup) => setup.fstop.clone(),
                    AnalysisDraft::Stb(setup) => setup.stop_freq.clone(),
                    other => panic!("{:?} is not in the fixture", other.kind()),
                },
            )
            .collect::<Vec<_>>()
    };
    let before = stops(&app);
    let mut studio = Studio::open(app, SimulationPage::Analyses, DESKTOP);
    studio.click(|label| label.starts_with("Analysis: Band one,"));
    studio.press(egui::Key::ArrowDown, egui::Modifiers::SHIFT);
    studio.press(egui::Key::ArrowDown, egui::Modifiers::SHIFT);

    studio.click(|label| label == "Stop");
    studio.press(egui::Key::A, egui::Modifiers::COMMAND);
    studio.send(vec![egui::Event::Text("2G".to_owned())]);
    studio.press(egui::Key::Enter, egui::Modifiers::NONE);
    assert_eq!(stops(&studio.app), ["2G", "2G", "2G"]);

    studio.app.state.workbench.activate(Workspace::Simulate);
    studio.app.execute_command_key(ids::UNDO);
    assert_eq!(
        stops(&studio.app),
        before,
        "one Undo takes the stop back from all three"
    );
}

/// The two-row list's fixture with two hundred temperatures, 26 °C to
/// 225 °C, and no other axis; and the analysis it selects.
fn two_hundred_temperatures() -> (RSpiceApp, rspice_app_state::product::AnalysisInstanceId) {
    use rspice_app_simulate::workbench::surfaces::simulate::page_runset::commit;
    use rspice_simulation_contract::run_set::{RunSetAction, RunSetDimensionKind};

    let mut app = two_row_list();
    let selected = app
        .state
        .simulate
        .active_analysis_instance
        .expect("the fixture selects a row");
    // Two hundred temperatures, 26 °C to 225 °C, and no other axis.
    let axes = app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter()
        .map(|dimension| (dimension.id.clone(), dimension.kind()))
        .collect::<Vec<_>>();
    for (id, kind) in axes {
        let temperature = kind == RunSetDimensionKind::Temperature;
        commit(
            &mut crate::workbench::features::cx(&mut app),
            RunSetAction::SetEnabled {
                id: id.clone(),
                enabled: temperature,
            },
        );
        if temperature {
            let text = (26..226)
                .map(|celsius: i32| celsius.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            commit(
                &mut crate::workbench::features::cx(&mut app),
                RunSetAction::SetValues { id, text },
            );
        }
    }
    (app, selected)
}

/// How `selected` runs at.
fn run_at_of(
    app: &RSpiceApp,
    selected: rspice_app_state::product::AnalysisInstanceId,
) -> rspice_simulation_contract::analysis_run_at::AnalysisRunAt {
    app.state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("plan")
        .instance(selected)
        .expect("the analysis")
        .run_at()
        .clone()
}

/// How many points the run set has, and the ones `selected` runs at.
fn points_of(
    app: &RSpiceApp,
    selected: rspice_app_state::product::AnalysisInstanceId,
) -> (usize, Vec<String>) {
    use rspice_simulation_contract::run_set;

    let setup = &app.state.model.sim_setup;
    let points = run_set::resolve(&setup.run_set).expect("the run set resolves");
    let visited =
        run_set::participating_point_keys(&run_at_of(app, selected), &points, setup.reference_pvt)
            .expect("the analysis's points resolve against the run set");
    (points.len(), visited)
}

/// Chosen points are ticked in the run set's point table, which opens from
/// the editor's Points row. Among two hundred points nothing is refused; a
/// value typed in the table's filter narrows it to the points at that value;
/// a box pressed there takes its point out of the analysis's run; and the
/// choice is the plan's, so it is still there when the table opens again.
#[test]
fn chosen_points_are_ticked_in_the_point_table_among_two_hundred() {
    use rspice_simulation_contract::analysis_run_at::AnalysisRunAt;

    let (app, selected) = two_hundred_temperatures();
    let run_at = |app: &RSpiceApp| run_at_of(app, selected);
    let points = |app: &RSpiceApp| points_of(app, selected);
    assert_eq!(points(&app).0, 200);

    let mut studio = Studio::open(app, SimulationPage::Analyses, DESKTOP);
    studio.click(|label| label == "Points");
    studio.click(|label| label == "Chosen");
    let (total, visited) = points(&studio.app);
    assert_eq!(
        visited.len(),
        total,
        "Chosen starts from every point it ran at"
    );
    assert!(matches!(
        run_at(&studio.app),
        AnalysisRunAt::SelectedPoints(_)
    ));

    studio.click(|label| label == "Filter points");
    studio.send(vec![egui::Event::Text("125".to_owned())]);
    // 125 °C is the hundredth point; its box is the only one the filter
    // leaves.
    studio.click(|label| label == "100");
    let (_, visited) = points(&studio.app);
    assert_eq!(visited.len(), 199, "the box takes its point out of the run");

    studio.press(egui::Key::Escape, egui::Modifiers::NONE);
    studio.click(|label| label == "Points");
    assert_eq!(
        points(&studio.app).1,
        visited,
        "the table opens again on the points chosen"
    );
}

/// A filtered set of points is ticked or cleared as one: Ctrl+A selects the
/// rows the filter shows and Space clears every one of them together, as
/// one step of Undo. The table's head holds no box to do it with.
#[test]
fn space_clears_every_selected_point_of_a_filter_as_one_step_of_undo() {
    use rspice_app_workbench::workbench::framework::command_registry::ids;

    let (app, selected) = two_hundred_temperatures();
    let points = |app: &RSpiceApp| points_of(app, selected);
    let mut studio = Studio::open(app, SimulationPage::Analyses, DESKTOP);
    studio.click(|label| label == "Points");
    studio.click(|label| label == "Chosen");
    assert_eq!(points(&studio.app).1.len(), 200);
    assert!(
        !studio.announces(|label| label.starts_with("Every row")),
        "no head holds a box"
    );

    // 120 °C, 200 °C to 209 °C and 220 °C: twelve points.
    studio.click(|label| label == "Filter points");
    studio.send(vec![egui::Event::Text("20".to_owned())]);
    // A press on a row's value rather than its box selects the row: the
    // 120 °C point, the run set's 95th.
    let row = studio
        .controls
        .iter()
        .find(|(label, _)| label == "95")
        .map(|(_, rect)| *rect)
        .expect("the 120 \u{b0}C point's box");
    studio.send(click_events(egui::pos2(
        row.right() + 120.0,
        row.center().y,
    )));
    studio.press(egui::Key::A, egui::Modifiers::COMMAND);
    studio.press(egui::Key::Space, egui::Modifiers::NONE);
    let (_, visited) = points(&studio.app);
    assert_eq!(visited.len(), 188, "Space cleared the twelve points shown");

    studio.app.state.workbench.activate(Workspace::Simulate);
    studio.app.execute_command_key(ids::UNDO);
    assert_eq!(
        points(&studio.app).1.len(),
        200,
        "one Undo puts all twelve back"
    );
}

/// What a DC sweep steps is chosen in its Sweep row, and the name under it
/// is written to the plan as the `.dc` line takes it: the same line the
/// name typed by hand into the old Source well wrote.
#[test]
fn a_dc_sweep_steps_the_kind_its_sweep_row_chooses() {
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};

    let mut app = RSpiceApp::test_instance();
    let sweep = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the test instance has a stable plan")
        .insert(AnalysisKind::DcSweep)
        .map(|(id, _)| id)
        .expect("a DC sweep inserts");
    app.state.simulate.active_analysis_instance = Some(sweep);
    let line = |app: &RSpiceApp| match app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("plan")
        .instance(sweep)
        .expect("the sweep")
        .draft()
    {
        AnalysisDraft::DcSweep(setup) => setup.to_config().expect("reads").to_spice(),
        other => panic!("{:?} is not the sweep", other.kind()),
    };
    let mut studio = Studio::open(app, SimulationPage::Analyses, DESKTOP);
    assert_eq!(line(&studio.app), ".dc V1 0 5 0.01");

    studio.click(|label| label == "Sweep");
    studio.click(|label| label == "Temperature");
    assert_eq!(line(&studio.app), ".dc TEMP 0 5 0.01");
    assert!(
        !studio.announces(|label| label == "Source"),
        "a temperature has no name to pick"
    );

    for (kind, row, name) in [
        ("Design variable", "Variable", "rload"),
        ("Device parameter", "Parameter", "R1:R"),
        ("Source", "Source", "VIN"),
    ] {
        studio.click(|label| label == "Sweep");
        studio.click(|label| label == kind);
        studio.click(|label| label == row);
        studio.send(vec![egui::Event::Text(name.to_owned())]);
        studio.press(egui::Key::Enter, egui::Modifiers::NONE);
        assert_eq!(line(&studio.app), format!(".dc {name} 0 5 0.01"), "{kind}");
        assert!(
            studio.announces(|label| label == row),
            "the {row} row stays while it holds {name}"
        );
    }
}
