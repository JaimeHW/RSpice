//! A run and what follows it, through whole application frames.

use super::veriloga_flow_tests::User;
use super::*;
use crate::workbench::session::project_transactions::create_example_project;
use rspice_app_results::workbench::documents::result_document::AnalysisPresentationKey;
use rspice_app_results::workbench::documents::result_document::ResultViewer;
use rspice_app_results::workbench::documents::result_document::waveform_plotted;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::workbench::examples::EXAMPLES;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::docks::console::CONSOLE_BODY_PADDING_TOP;
use rspice_app_workbench::workbench::state::workbench_session::ConsolePage;
use rspice_results::result_presentation::SourceWaveformPresentationKey;

/// The RC low-pass example's project, on its own short transient, the
/// session settled on it.
fn example_project() -> User {
    let mut app = RSpiceApp::test_instance();
    create_example_project(&mut app.state, EXAMPLES[0]).expect("the example opens as a project");
    User::new(app)
}

fn run_has_ended(app: &RSpiceApp, before: usize) -> bool {
    let simulation = &app.state.model.simulation;
    simulation.retained.runs.len() > before
        && !simulation.execution.has_active_execution()
        && !simulation.execution.trigger_simulation
}

fn newest_run(user: &User) -> u64 {
    user.app
        .state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .map(|run| run.id)
        .max()
        .expect("a run is retained")
}

fn active_run(user: &User) -> Option<u64> {
    user.app
        .state
        .model
        .simulation
        .active_run()
        .map(|run| run.id)
}

/// Press Run as the toolbar does and frame until the run has ended.
/// The status bar's run segment, by the name it is spoken by.
fn run_segment(user: &User) -> Option<String> {
    user.named
        .iter()
        .map(|(name, _)| name)
        .find(|name| name.contains("Run 1 complete \u{b7}"))
        .cloned()
}

fn run_to_its_end(user: &mut User) {
    let before = user.app.state.model.simulation.retained.runs.len();
    assert!(user.app.command_key_enabled(SimulateCommand::Run.key()));
    user.app.execute_command_key(SimulateCommand::Run.key());
    user.wait_for("the run", |app| {
        let simulation = &app.state.model.simulation;
        simulation.retained.runs.len() > before
            && !simulation.execution.has_active_execution()
            && !simulation.execution.trigger_simulation
    });
    user.settle();
}

/// The page bar's Open Run N, clicked as a hand does: the pointer arrives,
/// rests, presses and lets go, on the frames a window delivers them. It opens the test's newest run
/// in Results, whichever run was selected.
#[test]
fn open_run_on_the_page_bar_opens_that_run_in_results() {
    let mut user = example_project();
    run_to_its_end(&mut user);
    run_to_its_end(&mut user);
    let simulation = &mut user.app.state.model.simulation;
    let newest = simulation
        .retained
        .runs
        .iter()
        .map(|run| run.id)
        .max()
        .expect("the runs are retained");
    assert!(simulation.select_run_by_sequence(newest - 1));
    user.app.state.workbench.activate(Workspace::Simulate);
    user.settle();

    let link = user.expect(&format!("Open Run {newest}")).center();
    user.frame(vec![egui::Event::PointerMoved(link)]);
    user.settle();
    user.press(link, egui::PointerButton::Primary);
    user.settle();

    assert_eq!(user.app.state.workbench.workspace, Workspace::Results);
    assert_eq!(
        user.app
            .state
            .model
            .simulation
            .active_run()
            .map(|run| run.id),
        Some(newest)
    );
}

/// From Results, a run leaves the reader where they are while it runs, and
/// when it completes it opens on Waves, whatever viewer Results last showed.
#[test]
fn a_finished_run_opens_in_results_on_waves_from_results() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Results);
    user.app.state.results.results.session.viewer = ResultViewer::Op;
    user.settle();

    user.app.execute_command_key(SimulateCommand::Run.key());
    user.wait_for("the run", |app| {
        let ended = run_has_ended(app, 0);
        if !ended {
            assert_eq!(app.state.workbench.workspace, Workspace::Results);
        }
        ended
    });
    user.settle();

    assert_eq!(user.app.state.workbench.workspace, Workspace::Results);
    assert_eq!(
        user.app.state.results.results.session.viewer,
        ResultViewer::Waves
    );
    assert_eq!(active_run(&user), Some(newest_run(&user)));
}

/// A run pressed on the netlist or the plan plots in the dock under it, as a
/// run pressed on the drawing does: the reader stays on the page.
#[test]
fn a_run_from_the_netlist_or_the_plan_plots_in_the_dock_under_it() {
    for workspace in [Workspace::Netlist, Workspace::Simulate] {
        let mut user = example_project();
        user.app.state.workbench.activate(workspace);
        user.settle();

        run_to_its_end(&mut user);

        assert_eq!(user.app.state.workbench.workspace, workspace);
        assert!(plot_pane_shown(&user), "pressed on {workspace:?}");
        assert_eq!(active_run(&user), Some(newest_run(&user)));
    }
}

/// A reader who went elsewhere while the run ran is left there. The run's
/// end is announced in the window's corner with the way to its results, and
/// the status bar's run segment states it and opens its details.
#[test]
fn a_run_that_ends_after_the_reader_moved_on_is_announced_in_the_corner() {
    let mut user = example_project();
    user.app.execute_command_key(SimulateCommand::Run.key());
    user.frame(Vec::new());
    user.app.state.workbench.activate(Workspace::Project);
    user.wait_for("the run", |app| run_has_ended(app, 0));
    user.settle();
    assert_eq!(user.app.state.workbench.workspace, Workspace::Project);

    let segment = run_segment(&user).expect("the run segment states the outcome");
    user.click(&segment);
    assert_eq!(
        user.app
            .state
            .results
            .run_details
            .as_ref()
            .map(|details| details.run_id),
        Some(1),
        "the run segment opens Run 1's details"
    );
    user.app.state.results.run_details = None;
    user.settle();

    let offer = user
        .named
        .iter()
        .find(|(name, _)| name.starts_with("Open in Results"))
        .map(|(name, _)| name.clone())
        .expect("the corner notice offers the run's results");
    user.click(&offer);
    assert_eq!(user.app.state.workbench.workspace, Workspace::Results);
    assert_eq!(
        user.app.state.results.results.session.viewer,
        ResultViewer::Waves
    );
    assert_eq!(active_run(&user), Some(1));
}

/// Whether the dock shows the run's plot under the page: its band's Open in
/// Results is on screen.
fn plot_pane_shown(user: &User) -> bool {
    user.app.state.workbench.dock_shows(ConsolePage::Plot) && user.find("Open in Results").is_some()
}

/// Where the dock draws its Plot page: the region the dock names after the
/// page, which is taller than the page's tab.
fn plot_page(user: &User) -> egui::Rect {
    user.named
        .iter()
        .filter(|(name, _)| name == "Plot")
        .map(|(_, rect)| *rect)
        .max_by(|a, b| a.height().total_cmp(&b.height()))
        .expect("the dock shows its Plot page")
}

/// Where the dock's strip draws its tab `name`, just above the Plot page.
fn dock_tab(user: &User, name: &str) -> egui::Rect {
    let page = plot_page(user);
    user.named
        .iter()
        .find(|(candidate, rect)| {
            candidate == name
                && rect.bottom() <= page.top() + 1.0
                && rect.bottom() >= page.top() - 40.0
        })
        .map(|(_, rect)| *rect)
        .unwrap_or_else(|| panic!("the dock's strip has no {name} tab"))
}

/// A run pressed on the drawing shows its plot on the dock's Plot page
/// below it and leaves the drawing the active page: the reader never leaves
/// the schematic, as Virtuoso, ADS and KiCad plot beside it.
#[test]
fn a_run_from_the_drawing_plots_below_it_and_stays_on_the_drawing() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    user.app.state.results.results.session.viewer = ResultViewer::Op;
    user.settle();
    assert!(!plot_pane_shown(&user), "no plot before any run");
    assert!(user.find("Plot").is_none(), "nor a Plot tab");

    run_to_its_end(&mut user);

    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
    assert!(
        plot_pane_shown(&user),
        "the first run opens the dock on Plot"
    );
    let page = plot_page(&user);
    let canvas = user.expect("Schematic canvas");
    assert!(
        page.top() >= canvas.bottom() - 1.0 && page.width() >= canvas.width() - 1.0,
        "the plot sits below the drawing, across its width: {page:?} under {canvas:?}"
    );
    let (plot, console) = (dock_tab(&user, "Plot"), dock_tab(&user, "Console"));
    assert!(
        plot.left() < console.left(),
        "Plot is the strip's first tab: {plot:?} before {console:?}"
    );
    assert_eq!(
        user.app.state.results.results.session.viewer,
        ResultViewer::Waves
    );
    assert_eq!(active_run(&user), Some(newest_run(&user)));
    assert!(
        !user
            .named
            .iter()
            .any(|(name, _)| name.starts_with("Open in Results:") || name.starts_with("Show plot:")),
        "nothing floats over a plot that is on screen"
    );

    user.click("Open in Results");
    assert_eq!(
        user.app.state.workbench.workspace,
        Workspace::Results,
        "the page's band opens the run in Results"
    );
    assert_eq!(active_run(&user), Some(newest_run(&user)));
    assert_eq!(
        user.app.state.results.results.session.viewer,
        ResultViewer::Waves,
        "on the sheet the page showed"
    );
}

/// The Plot page is for looking at the run's waveforms under the drawing:
/// one band of tools over the plot, no row spent on Results' sheet tabs or
/// the analysis' name, and a drawing the view showed whole stays whole
/// above it.
#[test]
fn the_plot_page_is_one_band_over_its_plot_and_the_drawing_stays_in_sight() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
    run_to_its_end(&mut user);

    let page = plot_page(&user);
    for tab in ["Waves", "FFT", "Table", "Eye", "Manifest", "TR"] {
        assert!(
            !user
                .named
                .iter()
                .any(|(name, rect)| name == tab && page.intersects(*rect)),
            "the page spends no row on {tab}"
        );
    }
    // The band reaches back over the page's top inset, to the strip's rule.
    let band = egui::Rect::from_min_size(
        page.min - egui::vec2(0.0, CONSOLE_BODY_PADDING_TOP),
        egui::vec2(page.width(), 28.0),
    );
    for control in ["Cursors", "Y cursors", "Open in Results"] {
        let rect = user.expect(control);
        assert!(
            band.contains(rect.center()),
            "{control} is on the page's band: {rect:?} in {band:?}"
        );
    }
    let trace = user.expect("V(out)");
    assert!(
        page.contains(trace.center()) && trace.top() >= band.bottom() - 1.0,
        "the plot's own row names its traces under the band: {trace:?}"
    );

    let canvas = user.expect("Schematic canvas");
    let state = &user.app.state;
    let (min_x, min_y, max_x, max_y) =
        rspice_app_design::schematic::view::schematic_symbol_context(state)
            .sheet_content_bounds(state.model.schematic.document(), |_| true)
            .expect("the example draws a circuit");
    let editor = &state.model.schematic.session.editor;
    let screen = |x: i32, y: i32| {
        egui::pos2(
            canvas.left() + (editor.pan.0 + f64::from(x) * editor.zoom) as f32,
            canvas.top() + (editor.pan.1 + f64::from(y) * editor.zoom) as f32,
        )
    };
    let drawing = egui::Rect::from_two_pos(screen(min_x, min_y), screen(max_x, max_y));
    assert!(
        canvas.contains_rect(drawing),
        "the drawing stays whole above the dock: {drawing:?} in {canvas:?}"
    );
}

/// A drawing the reader has moved since it was fitted keeps the middle of
/// its view as the plot opens under it, at the zoom the reader left: the
/// dock takes its room from both ends of the view, and nothing is fitted
/// again over the reader's choice.
#[test]
fn a_drawing_the_reader_moved_keeps_its_middle_as_the_plot_opens() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
    {
        let editor = &mut user.app.state.model.schematic.session.editor;
        editor.pan = (editor.pan.0 + 40.0, editor.pan.1 - 25.0);
    }
    user.settle();
    let (middle, zoom) = middle_of_the_view(&user);
    let canvas = user.expect("Schematic canvas");
    run_to_its_end(&mut user);
    assert!(
        plot_pane_shown(&user),
        "the run opens its plot under the drawing"
    );
    assert!(
        user.expect("Schematic canvas").height() < canvas.height() - 50.0,
        "the plot takes its room from the canvas"
    );

    let (after, after_zoom) = middle_of_the_view(&user);
    assert_eq!(after_zoom, zoom, "the reader's zoom stands");
    let half_a_point = 0.5 / zoom;
    assert!(
        (after.0 - middle.0).abs() < half_a_point && (after.1 - middle.1).abs() < half_a_point,
        "the middle of the view stays the middle: {middle:?} then {after:?}"
    );
}

/// The drawing's point at the middle of the canvas, and the view's zoom.
fn middle_of_the_view(user: &User) -> ((f64, f64), f64) {
    let canvas = user.expect("Schematic canvas");
    let editor = &user.app.state.model.schematic.session.editor;
    let middle = |along: f32, pan: f64| (f64::from(along) * 0.5 - pan) / editor.zoom;
    (
        (
            middle(canvas.width(), editor.pan.0),
            middle(canvas.height(), editor.pan.1),
        ),
        editor.zoom,
    )
}

/// A dock the reader collapsed stays collapsed through the next run: the
/// status bar states the run, and the window's corner offers its plot, which
/// opens the dock on Plot again.
#[test]
fn a_dock_the_reader_collapsed_stays_collapsed_and_the_corner_offers_the_plot() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    user.click("Collapse console");
    assert!(!plot_pane_shown(&user), "the strip's chevron collapses it");

    run_to_its_end(&mut user);

    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
    assert!(
        !user.app.state.workbench.console_visible,
        "a collapsed dock stays collapsed"
    );
    assert!(
        user.named
            .iter()
            .any(|(name, _)| name.contains("Run 2 complete")),
        "the status bar states the run"
    );
    let offer = user
        .named
        .iter()
        .find(|(name, _)| name.starts_with("Show plot:"))
        .map(|(name, _)| name.clone())
        .expect("the corner offers the run's plot");
    user.click(&offer);
    assert!(
        plot_pane_shown(&user),
        "the corner's offer opens the dock on Plot"
    );
    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
    assert_eq!(active_run(&user), Some(2));
}

/// A reader who turned the dock to another page keeps it there through the
/// next run.
#[test]
fn a_dock_the_reader_turned_to_another_page_stays_on_it() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    let console = dock_tab(&user, "Console");
    user.press(console.center(), egui::PointerButton::Primary);
    user.settle();
    assert_eq!(user.app.state.workbench.console_page, ConsolePage::Console);

    run_to_its_end(&mut user);

    assert!(user.app.state.workbench.console_visible);
    assert_eq!(
        user.app.state.workbench.console_page,
        ConsolePage::Console,
        "the run leaves the dock on the reader's page"
    );
    assert!(!plot_pane_shown(&user));
}

/// The dock's top edge: where egui centres its splitter.
fn dock_top(user: &User) -> f32 {
    user.expect("Resize console and diagnostics").center().y
}

/// Where the dock's strip draws its tab `name`, whatever page it shows.
fn strip_tab(user: &User, name: &str) -> egui::Rect {
    let top = dock_top(user);
    user.named
        .iter()
        .find(|(candidate, rect)| {
            candidate == name && rect.top() >= top - 1.0 && rect.top() <= top + 40.0
        })
        .map(|(_, rect)| *rect)
        .unwrap_or_else(|| panic!("the dock's strip has no {name} tab"))
}

/// A run opens the Plot page tall enough to read its plot: until the reader
/// sets the dock's height, it stands at two fifths of the stage. The dock
/// has one height on every page, so a tab never moves it: the Console
/// stands where the plot did, and once the reader drags the splitter on any
/// page, every page and the next run keep their height.
#[test]
fn a_run_opens_the_plot_page_tall_and_a_tab_never_moves_the_dock() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
    let own = user.app.state.workbench.console_height;
    run_to_its_end(&mut user);
    let grown = dock_top(&user);
    // The dock's foot: where the Plot page, the lowest thing named for it,
    // ends.
    let foot = user
        .named
        .iter()
        .filter(|(name, _)| name == "Plot")
        .map(|(_, rect)| rect.bottom())
        .fold(f32::MIN, f32::max);
    let canvas = user.expect("Schematic canvas");
    let share = (foot - grown) / (foot - canvas.top());
    assert!(
        (share - 0.4).abs() < 0.03 && foot - grown > own + 1.0,
        "the Plot page stands at two fifths of the stage: {share} of it, from y={grown}"
    );

    user.press(
        strip_tab(&user, "Console").center(),
        egui::PointerButton::Primary,
    );
    user.settle();
    assert!(
        (dock_top(&user) - grown).abs() <= 1.0,
        "the Console stands where the plot did: its top at y={}, the plot's at y={grown}",
        dock_top(&user)
    );

    // The reader drags the splitter up, on the Console.
    let grip = user.expect("Resize console and diagnostics").center();
    let to = grip - egui::vec2(0.0, 80.0);
    user.frame(vec![egui::Event::PointerMoved(grip)]);
    user.frame(vec![egui::Event::PointerButton {
        pos: grip,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    }]);
    user.frame(vec![egui::Event::PointerMoved(
        grip - egui::vec2(0.0, 40.0),
    )]);
    user.frame(vec![egui::Event::PointerMoved(to)]);
    user.frame(vec![egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    user.settle();
    let dragged = dock_top(&user);
    assert!(
        dragged < grown - 60.0,
        "the drag sets the dock's height: its top at y={dragged}, from y={grown}"
    );

    user.press(
        strip_tab(&user, "Plot").center(),
        egui::PointerButton::Primary,
    );
    user.settle();
    assert!(
        (dock_top(&user) - dragged).abs() <= 1.0,
        "the Plot page keeps the height dragged on the Console: its top at y={}, dragged to y={dragged}",
        dock_top(&user)
    );

    run_to_its_end(&mut user);
    assert!(plot_pane_shown(&user));
    assert!(
        (dock_top(&user) - dragged).abs() <= 1.0,
        "the next run keeps the reader's height: its top at y={}, dragged to y={dragged}",
        dock_top(&user)
    );
}

/// Probing a net always shows its plot, even with the dock collapsed.
#[test]
fn probing_a_net_opens_the_plot_page() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    user.click("Collapse console");
    assert!(!plot_pane_shown(&user));

    probe_out_wire(&mut user);

    assert!(plot_pane_shown(&user), "the probe opens the dock on Plot");
    assert!(plotted(&user, "V(out)"));
    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
}

/// Before any run, a probe of a net the default Save all keeps anyway keeps
/// its flag on the drawing and writes no output to the test; the run then
/// plots the net beside what it plots of itself. Taking the flag off before
/// the run drops that plot.
#[test]
fn a_net_probed_before_any_run_keeps_its_flag_and_the_run_plots_it() {
    use rspice_app_design::schematic::view::context_menu::execute_context_action;
    use rspice_app_design::schematic::view::schematic_symbol_context;
    use rspice_app_design::workbench::app_state::interaction_state::ContextTarget;
    use rspice_schematic_editor::view::context_menu::ContextAction;

    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
    let outputs = |user: &User| {
        let model = &user.app.state.model;
        let plan = model.sim_setup.stable_analysis_plan().expect("a plan").id();
        model
            .workspace
            .content
            .plan_data(plan)
            .map_or(0, |payload| payload.saved_outputs.len())
    };
    let before = outputs(&user);
    // The input wire, from VIN to R1.
    let at = rspice_app_state::state::Point::new(140, 100);
    let probe = |user: &mut User| {
        let wire = user
            .app
            .state
            .model
            .schematic
            .document()
            .wires
            .iter()
            .find(|wire| wire.contains_point(at))
            .expect("the input wire")
            .id;
        let state = &mut user.app.state;
        state.design.interaction.context_target = Some((ContextTarget::Wire(wire), (at.x, at.y)));
        let symbol_context = schematic_symbol_context(state);
        execute_context_action(
            ContextAction::Probe,
            &mut state.canvas_parts(),
            at,
            &symbol_context,
        );
        user.settle();
    };
    let flags = |user: &User| {
        user.app
            .state
            .model
            .schematic
            .document()
            .probes
            .iter()
            .map(|probe| (probe.id, probe.reference.clone()))
            .collect::<Vec<_>>()
    };
    let net1_plotted = |user: &User| {
        let net1 = user
            .app
            .state
            .model
            .simulation
            .active_run()
            .expect("a run is open")
            .analyses
            .iter()
            .flat_map(|analysis| &analysis.waveforms)
            .map(|waveform| waveform.name.clone())
            .find(|name| name.eq_ignore_ascii_case("V(net1)"))
            .expect("Save all keeps every net");
        plotted(user, &net1)
    };

    // Probed, then the flag taken off: the run plots only its own.
    probe(&mut user);
    let placed = flags(&user);
    assert_eq!(placed.len(), 1, "the probe keeps its flag: {placed:?}");
    user.app.state.model.schematic.remove_probes(&[placed[0].0]);
    user.app.state.sync_active_schematic_to_workspace();
    user.settle();
    run_to_its_end(&mut user);
    assert!(!net1_plotted(&user), "the flag taken off drops the plot");
    assert!(plotted(&user, "V(out)"));

    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
    probe(&mut user);
    assert_eq!(outputs(&user), before, "Save all keeps the net already");
    let placed = flags(&user);
    assert_eq!(
        placed
            .iter()
            .map(|(_, reference)| reference.as_str())
            .collect::<Vec<_>>(),
        ["V(net1)"],
        "the flag is the record that the next run plots the net"
    );
    assert_eq!(
        user.app.state.prompt_text(),
        Some("V(net1) is plotted after the next run.")
    );
    run_to_its_end(&mut user);
    assert!(net1_plotted(&user), "the run plots the probed net");
    assert!(plotted(&user, "V(out)"), "beside what it plots of itself");
    assert_eq!(flags(&user), placed, "the flag stays after the run");
}

/// A probe on a transistor's collector pin before any run flags the current
/// into that pin, `I(Q1:c)`, saved as the engine's own terminal current;
/// the run then keeps it and plots it.
#[test]
fn a_pin_probe_plots_the_current_into_the_pin_after_the_run() {
    use rspice_app_design::schematic::view::context_menu::execute_context_action;
    use rspice_app_design::schematic::view::schematic_symbol_context;
    use rspice_app_design::workbench::app_state::interaction_state::ContextTarget;
    use rspice_schematic_editor::view::context_menu::ContextAction;

    let mut app = RSpiceApp::test_instance();
    let common_emitter = EXAMPLES
        .iter()
        .find(|example| example.name == "Common Emitter Amplifier")
        .expect("the common-emitter example");
    create_example_project(&mut app.state, *common_emitter).expect("the example opens");
    let mut user = User::new(app);
    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
    let q1 = user
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "Q1")
        .expect("Q1")
        .id;
    // Q1's collector pin end.
    let collector = rspice_app_state::state::Point::new(280, 140);
    let state = &mut user.app.state;
    state.design.interaction.context_target =
        Some((ContextTarget::Pin(q1), (collector.x, collector.y)));
    let symbol_context = schematic_symbol_context(state);
    execute_context_action(
        ContextAction::Probe,
        &mut state.canvas_parts(),
        collector,
        &symbol_context,
    );
    user.settle();
    let flags = user
        .app
        .state
        .model
        .schematic
        .document()
        .probes
        .iter()
        .map(|probe| (probe.reference.clone(), probe.source_expression.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        flags,
        [("I(Q1:c)".to_owned(), Some("@q1[ic]".to_owned()))],
        "{:?}",
        user.app.state.prompt_text()
    );

    run_to_its_end(&mut user);
    let run = user
        .app
        .state
        .model
        .simulation
        .active_run()
        .expect("a run is open");
    let names = run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .map(|waveform| waveform.name.clone())
        .collect::<Vec<_>>();
    let current = names
        .iter()
        .find(|name| name.as_str() == "I(Q1:c)")
        .unwrap_or_else(|| panic!("the run keeps the collector current: {names:?}"))
        .clone();
    assert!(plotted(&user, &current), "the run plots the probed current");
}

/// A result the design moved on from says so where the reader looks for the
/// run, never in the bar over its sheet: on Design the Plot tab carries the
/// state's glyph and its sentence, and the band leads with its mark; in
/// Results the run's row in the data browser and the Details' State row
/// carry the mark, and a press on it opens what the state says.
#[test]
fn an_out_of_date_result_is_marked_on_the_plot_tab_and_the_runs_row() {
    let marks = |user: &User| -> Vec<egui::Rect> {
        user.named
            .iter()
            .filter(|(name, _)| name.starts_with("Out of date: "))
            .map(|(_, rect)| *rect)
            .collect()
    };
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    assert!(
        !user
            .named
            .iter()
            .any(|(name, _)| name.starts_with("Plot, ")),
        "a complete result leaves the tab its name alone"
    );
    assert!(marks(&user).is_empty());

    // The plan moves on as its page adds an analysis, one it can still run.
    user.app
        .state
        .model
        .add_analysis_card_to_plan(".op")
        .expect("the plan takes an operating point");
    user.settle();

    assert!(
        user.named
            .iter()
            .any(|(name, _)| name.starts_with("Plot, Out of date \u{b7} ")),
        "the Plot tab carries the state and reads its sentence"
    );
    let band = marks(&user);
    let page = plot_page(&user);
    assert_eq!(band.len(), 1, "the band leads with the mark: {band:?}");
    assert!(page.contains(band[0].center()));

    user.click("Open in Results");
    user.app.state.workbench.navigator_visible = true;
    user.app.state.workbench.inspector_visible = true;
    user.settle();
    let viewer = user
        .named
        .iter()
        .find(|(name, _)| name.ends_with("result viewer"))
        .map(|(_, rect)| *rect)
        .expect("Results shows its sheet");
    let shown = marks(&user);
    assert_eq!(
        shown.len(),
        2,
        "the run's row and the Details' State row: {shown:?}"
    );
    assert!(
        shown
            .iter()
            .all(|mark| mark.right() <= viewer.left() || mark.left() >= viewer.right()),
        "nothing over the sheet carries it: {shown:?} beside {viewer:?}"
    );
    assert!(user.find("Out of date").is_none());
    let row = shown
        .iter()
        .min_by(|a, b| a.left().total_cmp(&b.left()))
        .copied()
        .expect("the browser's mark");
    user.press(row.center(), egui::PointerButton::Primary);
    user.settle();
    assert!(
        user.find("Out of date").is_some(),
        "a press opens what the state says"
    );

    // Its Run again runs the plan, as Run plan does.
    let before = user.app.state.model.simulation.retained.runs.len();
    user.click("Run again");
    user.wait_for("the run", |app| run_has_ended(app, before));
    user.settle();
    assert_eq!(active_run(&user), Some(newest_run(&user)));
}

/// Placing a cursor on the Plot page reads it there: the dock stays on the
/// page, and a cursor placed in Results opens no dock the reader collapsed.
#[test]
fn placing_a_cursor_keeps_the_dock_where_the_reader_left_it() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    if !user
        .app
        .state
        .results
        .results
        .session
        .cursor_tool
        .is_armed()
    {
        user.click("Cursors");
    }
    let page = plot_page(&user);
    user.press(
        egui::pos2(page.center().x, page.center().y + 20.0),
        egui::PointerButton::Primary,
    );
    user.settle();

    assert!(
        user.app.state.results.results.session.cursors.any(),
        "the click placed a cursor"
    );
    assert_eq!(user.app.state.workbench.console_page, ConsolePage::Plot);
    assert!(plot_pane_shown(&user));

    user.click("Open in Results");
    user.app.state.workbench.console_visible = false;
    user.app.state.results.results.session.clear_cursors();
    user.settle();
    let plot = user
        .named
        .iter()
        .find(|(name, _)| name.ends_with("result viewer"))
        .map(|(_, rect)| *rect)
        .expect("Results shows its sheet");
    user.press(plot.center(), egui::PointerButton::Primary);
    user.settle();

    assert!(
        user.app.state.results.results.session.cursors.any(),
        "the click placed a cursor"
    );
    assert!(
        !user.app.state.workbench.console_visible,
        "the collapsed dock stays collapsed"
    );
}

/// A re-run updates the plot in place: the signals the reader plotted stay
/// plotted, and the zoom they set stays set.
#[test]
fn a_rerun_keeps_the_plotted_signals_and_the_zoom() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    let name = unplotted_signal(&user);
    let (key, _) = signal(&user, &name);
    rspice_app_results::workbench::docks::navigator::results_actions::set_result_quantity_ticked(
        &mut user.app.state.results_parts(),
        &rspice_results_ui::selection::ResultBrowserSelectionKey::Waveform(key.clone()),
        true,
    );
    user.settle();
    assert!(plotted(&user, &name));
    let session = &mut user.app.state.results.results.session;
    session
        .analysis_plot_view_pane_mut(ResultViewer::Waves, key.analysis(), 0)
        .x = Some((1e-4, 2e-4));
    let zoom = session
        .analysis_plot_view_pane(ResultViewer::Waves, key.analysis(), 0)
        .x;
    assert_eq!(zoom, Some((1e-4, 2e-4)));

    run_to_its_end(&mut user);

    assert_eq!(active_run(&user), Some(2));
    assert!(plotted(&user, &name), "{name} stays plotted on the new run");
    let (key, _) = signal(&user, &name);
    assert_eq!(
        user.app
            .state
            .results
            .results
            .session
            .analysis_plot_view_pane(ResultViewer::Waves, key.analysis(), 0)
            .x,
        zoom,
        "the zoom stays as the reader set it"
    );
    assert!(plot_pane_shown(&user));
}

/// A reader who stayed on the page they pressed Run on has the results in
/// front of them, and nothing floats over them: the run segment states the
/// outcome, and Open in Results is not offered where the results are.
#[test]
fn a_run_whose_results_are_on_screen_raises_no_notice() {
    let mut user = example_project();
    run_to_its_end(&mut user);
    assert!(plot_pane_shown(&user));
    assert!(
        !user
            .named
            .iter()
            .any(|(name, _)| name.starts_with("Open in Results:")),
        "{:?}",
        user.named.iter().map(|(name, _)| name).collect::<Vec<_>>()
    );
    let segment = run_segment(&user).expect("the run segment states the outcome");
    let elapsed = rspice_app_state::quantity::format_elapsed(
        user.app.state.model.simulation.retained.runs[0].elapsed_time,
    );
    assert!(
        segment.ends_with(&format!("Run 1 complete \u{b7} {elapsed}")),
        "{segment}"
    );
    // The bar states the run once: no other segment names it again. The run
    // chip saying how the run ended is the toolbar's.
    assert!(
        !user
            .named
            .iter()
            .any(|(name, _)| name.contains("Run 1 \u{b7}")
                && !name.ends_with(" the Run button uses.")),
        "{:?}",
        user.named.iter().map(|(name, _)| name).collect::<Vec<_>>()
    );
    assert!(
        user.app.state.workbench.toasts.queued().is_empty(),
        "nothing floats over the plot"
    );
}

/// A run the checks refuse says why where it can be read, and the reader
/// stays on their page.
#[test]
fn a_refused_run_shows_its_problem_and_changes_no_page() {
    let mut user = example_project();
    // Two labels the deck folds into one node: an error the checks refuse.
    let schematic = &mut user.app.state.model.schematic;
    schematic.add_net_label(
        rspice_app_state::state::Point::new(600, 600),
        "sense".to_owned(),
    );
    schematic.add_net_label(
        rspice_app_state::state::Point::new(600, 700),
        "SENSE".to_owned(),
    );
    user.app.state.sync_active_schematic_to_workspace();
    user.settle();
    let workspace = user.app.state.workbench.workspace;

    user.app.execute_command_key(SimulateCommand::Run.key());
    user.wait_for("the checks to refuse the run", |app| {
        app.state
            .runs
            .preflight
            .report
            .as_ref()
            .is_some_and(|report| !report.blockers.is_empty())
    });
    user.settle();

    assert_eq!(user.app.state.workbench.workspace, workspace);
    assert!(user.app.state.workbench.console_visible);
    assert_eq!(user.app.state.workbench.console_page, ConsolePage::Problems);
    assert!(user.app.state.model.simulation.retained.runs.is_empty());
    assert_eq!(user.app.state.workbench.run_press_route, None);
}

/// A run pressed on a page with no plot under it leaves the reader there:
/// nothing hops to Results, and the window's corner offers the run.
#[test]
fn a_run_pressed_on_a_page_without_a_plot_leaves_the_reader_there() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Project);
    user.settle();
    run_to_its_end(&mut user);

    assert_eq!(user.app.state.workbench.workspace, Workspace::Project);
    assert!(
        user.named
            .iter()
            .any(|(name, _)| name.starts_with("Open in Results")),
        "the corner offers the run's results"
    );
}

/// A run with a failed task opens the dock on Runs with that task
/// selected, whose message says what to change; the reader stays on their
/// page.
#[test]
fn a_run_with_a_failed_task_opens_the_runs_tab_on_it() {
    use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;
    use rspice_app_state::state::{AnalysisResult, AnalysisType};
    use rspice_app_workbench::workbench::state::workbench_session::RunTask;

    let mut user = example_project();
    let workspace = user.app.state.workbench.workspace;
    user.app.state.workbench.run_press_route = Some(user.app.state.workbench.current_route());
    let run = user.app.state.model.simulation.start_run();
    run.lifecycle = Lifecycle::Running;
    let run_id = run.run_id;
    user.frame(Vec::new());
    let run = &mut user.app.state.model.simulation.retained.runs[0];
    run.add_analysis(AnalysisResult::new(1, AnalysisType::Transient, "TRAN"));
    run.add_analysis(AnalysisResult::failed(
        2,
        AnalysisType::Ac,
        "AC",
        "AC failed: node out has no DC path to ground; add a resistor to ground",
    ));
    run.success = false;
    run.finish_lifecycle(Lifecycle::Failed)
        .expect("a running run can fail");
    user.settle();

    assert_eq!(user.app.state.workbench.workspace, workspace);
    assert!(user.app.state.workbench.dock_shows(ConsolePage::Runs));
    assert_eq!(
        user.app.state.workbench.runs_view.selected,
        Some(RunTask {
            run: run_id,
            task: 1
        }),
        "the failed task is the one selected"
    );
    assert!(
        user.named.iter().any(|(name, _)| {
            name.contains("State: Error: Failed") && name.contains("add a resistor to ground")
        }),
        "its row says what to change"
    );
}

/// A failed run brings its own account up in the Console and leaves the
/// reader on their page, with nothing offered to open.
#[test]
fn a_failed_run_shows_its_problem_and_changes_no_page() {
    use rspice_app_state::diagnostics::{LogAnchor, LogSeverity, LogSource};
    use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;

    let mut user = example_project();
    let workspace = user.app.state.workbench.workspace;
    user.app.state.workbench.run_press_route = Some(user.app.state.workbench.current_route());
    let run = user.app.state.model.simulation.start_run();
    run.lifecycle = Lifecycle::Running;
    user.frame(Vec::new());
    let run = &mut user.app.state.model.simulation.retained.runs[0];
    run.success = false;
    run.finish_lifecycle(Lifecycle::Failed)
        .expect("a running run can fail");
    let line = user.app.state.model.log_buffer.log_anchored(
        LogSeverity::Error,
        LogSource::Run,
        "Run 1 failed: timestep too small",
        Some(LogAnchor::ResultRun { run_sequence: 1 }),
    );
    user.settle();

    assert_eq!(user.app.state.workbench.workspace, workspace);
    assert!(user.app.state.workbench.console_visible);
    assert_eq!(user.app.state.workbench.console_page, ConsolePage::Console);
    assert!(
        user.app
            .state
            .workbench
            .console_view
            .selection
            .is_some_and(|selection| selection.contains(line)),
        "the Console opens on the line that says what happened"
    );
    assert!(
        !user
            .named
            .iter()
            .any(|(name, _)| name.starts_with("Open in Results")),
        "nothing is offered to open"
    );
    assert!(!plot_pane_shown(&user), "a failed run opens no plot");
}

/// An operating point alone has nothing to plot: its values are on the
/// drawing and the status line says the run ended, so the run opens no plot
/// page and floats nothing over the drawing. Results opens on its operating
/// point.
#[test]
fn an_operating_point_run_opens_no_plot_page() {
    let mut user = example_project();
    let plan = user
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a plan");
    let ids = plan
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect::<Vec<_>>();
    for id in ids {
        plan.set_enabled(id, false).expect("the analysis exists");
    }
    plan.insert(rspice_app_state::simulation::plan::AnalysisKind::OperatingPoint)
        .expect("an operating point can be planned");
    user.settle();

    run_to_its_end(&mut user);

    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
    assert!(
        !plot_pane_shown(&user),
        "no page says there is nothing to plot"
    );
    assert!(
        !user
            .named
            .iter()
            .any(|(name, _)| name.starts_with("Open in Results:") || name.starts_with("Show plot:")),
        "nothing floats over the drawing"
    );
    assert!(
        user.app.state.workbench.toasts.queued().is_empty(),
        "no notice for the run"
    );
    assert_eq!(
        user.app.state.results.results.session.viewer,
        ResultViewer::Op
    );
}

/// Every example's Run opens Results on a plot of the circuit at work: a
/// plotted trace that moves across the time or the sweep, not a flat line at
/// its bias. A swing of a millivolt and a hundredth of its level is one the
/// plot's own scale shows.
#[test]
fn every_example_opens_on_a_plot_whose_trace_moves() {
    for example in EXAMPLES {
        let mut app = RSpiceApp::test_instance();
        create_example_project(&mut app.state, example).expect("the example opens as a project");
        let mut user = User::new(app);
        run_to_its_end(&mut user);

        let viewer = user.app.state.results.results.session.viewer;
        assert!(
            rspice_results::result_presentation::viewer_uses_wave_stack(viewer),
            "{} opens on {viewer:?}",
            example.name
        );
        let run = user
            .app
            .state
            .model
            .simulation
            .active_run()
            .expect("a run is open");
        let mut plotted = Vec::new();
        for analysis in &run.analyses {
            for waveform in &analysis.waveforms {
                let key = SourceWaveformPresentationKey::new(
                    AnalysisPresentationKey::new(run.dataset_id, analysis),
                    &waveform.name,
                );
                if waveform_plotted(
                    &user.app.state.model,
                    &user.app.state.results.results,
                    &key,
                    &waveform.name,
                    waveform.visible,
                ) {
                    let samples = waveform.y.read_whole().expect("the samples read");
                    let (low, high) = samples
                        .iter()
                        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), &y| {
                            (low.min(y), high.max(y))
                        });
                    plotted.push((waveform.name.clone(), samples.len(), low, high));
                }
            }
        }
        assert!(
            plotted.iter().any(|&(_, points, low, high)| {
                points > 2 && high - low > 1e-3 && high - low > 0.01 * low.abs().max(high.abs())
            }),
            "{}: a plotted trace moves: {plotted:?}",
            example.name
        );
    }
}

/// The Results page on Waves after a run, opened from the plot pane.
fn results_after_a_run() -> User {
    let mut user = example_project();
    run_to_its_end(&mut user);
    user.app.state.workbench.activate(Workspace::Results);
    user.app.state.workbench.navigator_visible = true;
    user.app.state.workbench.inspector_visible = true;
    user.settle();
    user
}

/// The presentation key of the active run's signal `name`, and whether the
/// run drew it by default.
fn signal(user: &User, name: &str) -> (SourceWaveformPresentationKey, bool) {
    let run = user
        .app
        .state
        .model
        .simulation
        .active_run()
        .expect("a run is open");
    run.analyses
        .iter()
        .find_map(|analysis| {
            let waveform = analysis
                .waveforms
                .iter()
                .find(|waveform| waveform.name == name)?;
            Some((
                SourceWaveformPresentationKey::new(
                    AnalysisPresentationKey::new(run.dataset_id, analysis),
                    name,
                ),
                waveform.visible,
            ))
        })
        .expect("the run holds the signal")
}

/// Whether the active run's signal `name` is on the plot.
fn plotted(user: &User, name: &str) -> bool {
    let (key, default) = signal(user, name);
    waveform_plotted(
        &user.app.state.model,
        &user.app.state.results.results,
        &key,
        name,
        default,
    )
}

/// A signal of the active run that is not on the plot.
fn unplotted_signal(user: &User) -> String {
    let run = user
        .app
        .state
        .model
        .simulation
        .active_run()
        .expect("a run is open");
    let names = run
        .analyses
        .iter()
        .flat_map(|analysis| {
            analysis
                .waveforms
                .iter()
                .map(|waveform| waveform.name.clone())
        })
        .collect::<Vec<_>>();
    names
        .into_iter()
        .find(|name| !plotted(user, name))
        .expect("a signal is off the plot")
}

fn selected_signal(user: &User) -> Option<String> {
    user.app
        .state
        .results
        .results
        .valid_selected_trace(&user.app.state.model.simulation)
        .map(|selected| selected.source_name().to_owned())
}

/// A tick plots its signal at once and unticking removes it, and the row's
/// tick, the strip's legend and the Inspector say the same thing throughout.
#[test]
fn ticking_a_signal_plots_it_and_unticking_removes_it() {
    let mut user = results_after_a_run();
    let name = unplotted_signal(&user);
    let tick = format!("Plot {name}");
    let chip = format!("Toggle {name} visibility");
    assert_eq!(user.ticked(&tick), Some(false));

    user.click(&tick);
    assert!(plotted(&user, &name), "a tick plots at once");
    assert_eq!(user.ticked(&tick), Some(true));
    assert_eq!(user.ticked(&chip), Some(true), "the legend shows it");
    assert_eq!(selected_signal(&user), None, "a tick selects nothing");

    user.click(&tick);
    assert!(!plotted(&user, &name), "unticking removes it");
    assert_eq!(user.ticked(&tick), Some(false));
    assert_ne!(user.ticked(&chip), Some(true), "and the legend lets it go");
}

/// A click on a row selects it for the Inspector and plots nothing; a double
/// click plots it and shows its statistics. The Inspector's button toggles
/// the same membership the tick shows.
#[test]
fn a_click_selects_a_signal_and_a_double_click_plots_and_inspects_it() {
    let mut user = results_after_a_run();
    let name = unplotted_signal(&user);
    let tick = format!("Plot {name}");
    // On the row's name, just right of its tick: the Inspector's list of
    // saved outputs prints the same name.
    let tick_rect = user.expect(&tick);
    let row = egui::pos2(tick_rect.right() + 24.0, tick_rect.center().y);

    user.press(row, egui::PointerButton::Primary);
    user.settle();
    assert_eq!(selected_signal(&user).as_deref(), Some(name.as_str()));
    assert!(!plotted(&user, &name), "a click plots nothing");
    assert!(user.find("Show trace").is_some());

    // Past the double-click interval, so the next two presses are their own.
    for _ in 0..30 {
        user.frame(Vec::new());
    }
    user.press(row, egui::PointerButton::Primary);
    user.press(row, egui::PointerButton::Primary);
    user.settle();
    assert!(plotted(&user, &name), "a double click plots it");
    assert_eq!(selected_signal(&user).as_deref(), Some(name.as_str()));
    assert!(user.app.state.workbench.inspector_visible);
    // A stored trace's statistics are read off the frame and arrive a few frames later.
    let measured = (0..400).any(|_| {
        user.frame(Vec::new());
        let computing = user.find("Computing\u{2026}").is_some();
        if computing {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        !computing
    });
    assert!(
        measured && user.find("Average").is_some(),
        "with its statistics"
    );
    assert_eq!(user.ticked(&tick), Some(true));

    user.click("Hide trace");
    assert!(
        !plotted(&user, &name),
        "the Inspector's button takes it off"
    );
    assert_eq!(user.ticked(&tick), Some(false), "and the tick follows");
    user.click("Show trace");
    assert!(plotted(&user, &name), "and puts it back");
    assert_eq!(user.ticked(&tick), Some(true));
}

/// The example's wire that carries `out`, and the point its label names.
fn out_wire(user: &User) -> (u64, rspice_app_state::state::Point) {
    let document = user.app.state.model.schematic.document();
    let at = document
        .net_labels
        .iter()
        .find(|label| label.name == "out")
        .expect("the example names its output")
        .pos;
    let wire = document
        .wires
        .iter()
        .find(|wire| wire.contains_point(at))
        .expect("a wire carries the label")
        .id;
    (wire, at)
}

/// The Probe row of the menu opened on the wire that carries `out`.
fn probe_out_wire(user: &mut User) {
    use rspice_app_design::schematic::view::context_menu::execute_context_action;
    use rspice_app_design::schematic::view::schematic_symbol_context;
    use rspice_app_design::workbench::app_state::interaction_state::ContextTarget;
    use rspice_schematic_editor::view::context_menu::ContextAction;

    let (wire, at) = out_wire(user);
    let state = &mut user.app.state;
    state.design.interaction.context_target = Some((ContextTarget::Wire(wire), (at.x, at.y)));
    let symbol_context = schematic_symbol_context(state);
    execute_context_action(
        ContextAction::Probe,
        &mut state.canvas_parts(),
        at,
        &symbol_context,
    );
    user.settle();
}

/// A probe of a net the last run holds plots that run's trace at once,
/// through the tick the Data Browser uses, so the row, the legend and the
/// strip all show it, and selects it. A second probe leaves it plotted.
#[test]
fn probing_a_net_the_run_holds_plots_its_trace() {
    use rspice_app_results::workbench::docks::navigator::results_actions::set_result_quantity_ticked;
    use rspice_results_ui::selection::ResultBrowserSelectionKey;

    let mut user = results_after_a_run();
    let name = "V(out)";
    let (key, _) = signal(&user, name);
    set_result_quantity_ticked(
        &mut user.app.state.results_parts(),
        &ResultBrowserSelectionKey::Waveform(key),
        false,
    );
    user.settle();
    assert!(!plotted(&user, name));

    probe_out_wire(&mut user);
    assert!(plotted(&user, name), "the probe plots the run's trace");
    assert_eq!(user.ticked(&format!("Plot {name}")), Some(true));
    assert_eq!(selected_signal(&user).as_deref(), Some(name));
    assert_eq!(
        user.app.state.prompt_text(),
        Some("V(out) added to the plot.")
    );

    probe_out_wire(&mut user);
    assert!(plotted(&user, name), "a second probe leaves it plotted");
    assert_eq!(
        user.app.state.prompt_text(),
        Some("V(out) is already in the plot.")
    );
}

/// The net inspector's Plot button says whether the net's trace is on the
/// plot, and a press takes it off or puts it back.
#[test]
fn the_net_inspector_plot_button_reads_and_toggles_the_plot() {
    let mut user = results_after_a_run();
    let name = "V(out)";
    assert!(plotted(&user, name), "a first run plots the named net");
    let (wire, _) = out_wire(&user);
    user.app.state.workbench.activate(Workspace::Design);
    user.app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_wire_segment(wire, 0);
    user.settle();

    // The button shows "Plot V" under the net's name and is read out with
    // the trace it plots.
    assert_eq!(user.ticked("Plot V(out)"), Some(true), "the button is lit");
    user.click("Plot V(out)");
    assert!(!plotted(&user, name), "a press takes it off the plot");
    assert_eq!(user.ticked("Plot V(out)"), Some(false));
    user.click("Plot V(out)");
    assert!(plotted(&user, name), "and a second puts it back");
    assert_eq!(user.ticked("Plot V(out)"), Some(true));
}

/// Whether the Inspector shows the sheet's editor: its Title block section.
fn inspector_shows_the_sheet(user: &User) -> bool {
    user.find("Title block").is_some()
}

/// Whether the Inspector shows the trace selected on the plot.
fn inspector_shows_the_trace(user: &User) -> bool {
    user.find("Selected trace").is_some()
}

/// Press the legend entry of the plotted `name` on the dock's Plot page.
fn press_the_legend_entry(user: &mut User, name: &str) {
    let page = plot_page(user);
    let entry = user
        .named
        .iter()
        .find(|(candidate, rect)| candidate == name && page.contains(rect.center()))
        .map(|(_, rect)| *rect)
        .unwrap_or_else(|| panic!("the plot's legend names {name}"));
    user.press(entry.center(), egui::PointerButton::Primary);
    user.settle();
}

/// The Inspector edits what the reader pressed last, the drawing or the plot
/// under it, as the property editors of ADE Explorer and ADS follow the
/// window clicked last. With a probed trace still selected on the plot, a
/// press on the empty sheet and Sheet properties each show the sheet's
/// editor; a press on the trace shows it again; and a selection made on the
/// drawing by other means, as Find makes, shows what it selected.
#[test]
fn the_inspector_follows_the_drawing_or_the_plot_pressed_last() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    probe_out_wire(&mut user);
    assert_eq!(selected_signal(&user).as_deref(), Some("V(out)"));
    assert!(
        inspector_shows_the_sheet(&user),
        "a probe selects the trace and leaves the Inspector on the drawing"
    );

    press_the_legend_entry(&mut user, "V(out)");
    assert!(
        inspector_shows_the_trace(&user),
        "a press on the trace shows it"
    );
    assert!(!inspector_shows_the_sheet(&user));

    // Low on the sheet's left, clear of the drawing and of the path chip
    // that stands at the canvas's top-left corner.
    let canvas = user.expect("Schematic canvas");
    user.press(
        canvas.left_bottom() + egui::vec2(80.0, -60.0),
        egui::PointerButton::Primary,
    );
    user.settle();
    assert_eq!(
        selected_signal(&user).as_deref(),
        Some("V(out)"),
        "the trace stays selected on the plot"
    );
    assert!(
        inspector_shows_the_sheet(&user),
        "a press on the empty sheet shows the sheet's editor"
    );
    assert!(!inspector_shows_the_trace(&user));

    press_the_legend_entry(&mut user, "V(out)");
    assert!(
        inspector_shows_the_trace(&user),
        "the trace's properties come back"
    );
    user.app.execute_command_key(
        rspice_app_sheets::workbench::sheets::commands::SheetsCommand::SheetProperties.key(),
    );
    user.settle();
    assert!(
        inspector_shows_the_sheet(&user),
        "Sheet properties shows the sheet's editor"
    );
    assert!(!inspector_shows_the_trace(&user));

    press_the_legend_entry(&mut user, "V(out)");
    assert!(inspector_shows_the_trace(&user));
    let (wire, _) = out_wire(&user);
    user.app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_wire_segment(wire, 0);
    user.settle();
    assert!(
        user.find("Plot V(out)").is_some() && !inspector_shows_the_trace(&user),
        "a net selected on the drawing takes the Inspector"
    );

    // A value being typed in the Inspector is applied as the plot takes it,
    // as it is when the reader leaves the field for the canvas.
    let resistor = user
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "R1")
        .map(|component| component.id)
        .expect("the example has R1");
    let selection = &mut user.app.state.model.schematic.session.editor.selection;
    selection.clear();
    selection.select_component(resistor);
    user.settle();
    user.focus_on("Resistance, \u{3a9}");
    user.frame(vec![
        egui::Event::Key {
            key: egui::Key::A,
            physical_key: Some(egui::Key::A),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        },
        egui::Event::Text("2k".to_owned()),
    ]);
    press_the_legend_entry(&mut user, "V(out)");
    assert!(inspector_shows_the_trace(&user));
    assert_eq!(
        user.component(resistor).value,
        "2k",
        "the value typed is applied"
    );
}

/// A source and a 1 kΩ load to ground on a new project's top sheet: `kind`
/// with `params` across the load.
fn new_project_driven_by(kind: rspice_app_state::state::ComponentType, params: &str) -> User {
    use rspice_app_state::state::{ComponentType, Point};
    let (mut user, _) = super::veriloga_flow_tests::new_project();
    let plus = Point::new(200, 200);
    let source = user.place(kind, plus);
    if !params.is_empty() {
        let placed = user.component(source);
        let mut set = placed.clone();
        params.clone_into(&mut set.params);
        assert_eq!(
            user.app
                .state
                .model
                .edit_component_transaction(&placed, set, "edit source"),
            Ok(true)
        );
    }
    let minus = user.second_terminal(source);
    user.wire(&[minus, minus + Point::new(0, 20)]);
    user.place(ComponentType::Ground, minus + Point::new(0, 20));
    let out = plus + Point::new(100, 0);
    user.wire(&[plus, out]);
    let load = user.place(ComponentType::Resistor, out);
    let load_minus = user.second_terminal(load);
    user.wire(&[load_minus, load_minus + Point::new(0, 20)]);
    user.place(ComponentType::Ground, load_minus + Point::new(0, 20));
    user.settle();
    user
}

/// The enabled analyses of the active plan, as drafts.
fn planned(user: &User) -> Vec<rspice_simulation_contract::analysis_draft::AnalysisDraft> {
    user.app
        .state
        .model
        .sim_setup
        .enabled_analysis_instances()
        .map(|instance| instance.draft().clone())
        .collect()
}

#[test]
fn source_defaults_choose_the_first_run() {
    use rspice_app_state::state::ComponentType;
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    for (kind, expected) in [
        (ComponentType::VoltageSourceExp, "5u"),
        (ComponentType::CurrentSourcePwl, "10u"),
        (ComponentType::CurrentSourceAc, "ac"),
    ] {
        let mut user = new_project_driven_by(kind, "");
        if kind == ComponentType::CurrentSourceAc {
            let source = user
                .app
                .state
                .model
                .schematic
                .document()
                .components
                .iter()
                .find(|c| c.kind == kind)
                .unwrap()
                .clone();
            assert_eq!(
                rspice_design::schematic::value_label::component_value_label(&source),
                "AC: 1 A"
            );
            user.app
                .state
                .model
                .schematic
                .session
                .editor
                .selection
                .select_only_component(source.id);
            user.settle();
            #[cfg(not(target_arch = "wasm32"))]
            crate::feature_tests::desktop_review::capture(&mut user.app, "source-defaults");
        }
        run_to_its_end(&mut user);
        match planned(&user).as_slice() {
            [AnalysisDraft::Transient(setup)] => assert_eq!(setup.stop, expected),
            [AnalysisDraft::Ac(_)] => assert_eq!(expected, "ac"),
            other => panic!("wrong first analysis for {kind:?}: {other:?}"),
        }
        let run = &user.app.state.model.simulation.retained.runs[0];
        assert!(run.analyses.iter().all(|analysis| analysis.success));
    }
}

/// The first Run of a new project's plan runs what its drawing asks for: a
/// 1 kHz sine gives a transient over five of its periods, which the plan
/// holds and the Console states. The plan stays Run's to choose, and a
/// second Run of the same drawing leaves it as it stands.
#[test]
fn a_new_projects_first_run_shows_five_periods_of_its_sine() {
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    let mut user = new_project_driven_by(
        rspice_app_state::state::ComponentType::VoltageSourceSin,
        "freq=1k",
    );
    let untouched = |user: &User| {
        user.app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .is_ok_and(|plan| plan.is_untouched())
    };
    assert!(untouched(&user), "drawing edits no plan");

    run_to_its_end(&mut user);
    let analyses = planned(&user);
    let [AnalysisDraft::Transient(setup)] = analyses.as_slice() else {
        panic!("one transient: {analyses:?}");
    };
    assert_eq!(setup.stop, "5m");
    assert!(
        untouched(&user),
        "the plan stays Run's until someone edits it"
    );
    assert!(
        user.app.state.model.log_buffer.entries().any(|entry| entry
            .message
            .contains("Run chose Transient, 5 ms: five periods of V1")),
        "the choice is stated"
    );
    let run = &user.app.state.model.simulation.retained.runs[0];
    let end = run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .find_map(|wave| wave.x.samples(..).last())
        .expect("the run holds a waveform");
    assert!((end - 5e-3).abs() < 1e-6, "the run ends at {end} s");

    let revision = user
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .map(|plan| plan.revision())
        .unwrap();
    run_to_its_end(&mut user);
    assert_eq!(
        user.app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .map(|plan| plan.revision())
            .unwrap(),
        revision,
        "a second Run leaves the plan as it stands"
    );
}

/// A drawing with only a DC source settles to an operating point, and one
/// whose source carries only an AC magnitude sweeps it.
#[test]
fn a_new_projects_first_run_settles_a_dc_drawing_and_sweeps_an_ac_one() {
    use rspice_app_state::state::ComponentType;
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    let mut user = new_project_driven_by(ComponentType::VoltageSource, "");
    run_to_its_end(&mut user);
    assert!(
        matches!(
            planned(&user).as_slice(),
            [AnalysisDraft::OperatingPoint(_)]
        ),
        "{:?}",
        planned(&user)
    );

    // The sweep solves the operating point it linearizes about itself, so the
    // plan holds the sweep alone.
    let mut user = new_project_driven_by(ComponentType::VoltageSourceAc, "");
    run_to_its_end(&mut user);
    assert!(
        matches!(planned(&user).as_slice(), [AnalysisDraft::Ac(_)]),
        "{:?}",
        planned(&user)
    );
}

/// Switch the drawing's source `from` to the function `to`, as the
/// inspector's Function row does, with `value` and `params` its new card.
fn switch_source(
    user: &mut User,
    from: rspice_app_state::state::ComponentType,
    to: rspice_app_state::state::ComponentType,
    value: &str,
    params: &str,
) {
    use rspice_app_state::state::SchematicReplacementTargetSpec;
    let id = user
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.kind == from)
        .map(|component| component.id)
        .expect("the drawing holds the source");
    let schematic = &mut user.app.state.model.schematic;
    schematic.session.editor.selection.select_only_component(id);
    let authority = schematic
        .replacement_authority()
        .expect("the source can change its function");
    schematic
        .replace_selected_instance(&authority, &SchematicReplacementTargetSpec::primitive(to))
        .expect("the function changes in place");
    let placed = user.component(id);
    let mut set = placed.clone();
    value.clone_into(&mut set.value);
    params.clone_into(&mut set.params);
    user.app
        .state
        .model
        .edit_component_transaction(&placed, set, "edit source")
        .expect("the source takes its card");
    user.settle();
}

/// Run chooses again on every Run until someone edits the plan: a DC
/// source settles to an operating point, and switched to a 10 ms pulse the
/// next Run shows five periods of it on the plot. Once the reader edits the
/// plan, it is theirs, and a Run runs it whatever the drawing holds.
#[test]
fn run_chooses_again_from_the_sources_until_the_plan_is_edited() {
    use rspice_app_state::state::ComponentType;
    use rspice_app_state::workbench::app_state::design_history::SetupParts;
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    let end_of_run = |user: &User| {
        user.app
            .state
            .model
            .simulation
            .active_run()
            .expect("a run is open")
            .analyses
            .iter()
            .flat_map(|analysis| &analysis.waveforms)
            .find_map(|wave| wave.x.samples(..).last())
            .expect("the run holds a waveform")
    };
    let mut user = new_project_driven_by(ComponentType::VoltageSource, "");
    run_to_its_end(&mut user);
    assert!(
        matches!(
            planned(&user).as_slice(),
            [AnalysisDraft::OperatingPoint(_)]
        ),
        "{:?}",
        planned(&user)
    );

    switch_source(
        &mut user,
        ComponentType::VoltageSource,
        ComponentType::VoltageSourcePulse,
        "0",
        "v2=5 pw=5m per=10m",
    );
    run_to_its_end(&mut user);
    let analyses = planned(&user);
    let [AnalysisDraft::Transient(setup)] = analyses.as_slice() else {
        panic!("one transient: {analyses:?}");
    };
    assert_eq!(setup.stop, "50m", "five periods of the pulse");
    let end = end_of_run(&user);
    assert!((end - 50e-3).abs() < 1e-6, "the run ends at {end} s");
    assert!(plot_pane_shown(&user), "the run plots below the drawing");
    let names = user
        .app
        .state
        .model
        .simulation
        .active_run()
        .expect("a run is open")
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .map(|wave| wave.name.clone())
        .collect::<Vec<_>>();
    assert!(
        names.iter().any(|name| plotted(&user, name)),
        "a waveform is on the plot: {names:?}"
    );
    assert!(
        user.app.state.model.log_buffer.entries().any(|entry| entry
            .message
            .contains("Run chose Transient, 50 ms: five periods of V1")),
        "the choice is stated"
    );
    // The results of both runs are written as the plan Run chose stands,
    // unsaved, with nothing said against them.
    let refused = |app: &RSpiceApp| {
        app.state
            .model
            .log_buffer
            .entries()
            .any(|entry| entry.message.contains("not written to the project file"))
    };
    user.wait_for("the results written", |app| {
        !rspice_app_services::workbench::lifecycle::project_lifecycle::results_unsaved(&app.state)
            || refused(app)
    });
    assert!(!refused(&user.app), "the results are written");
    // Saving the project keeps the plan Run chose, and the operating point
    // it retired keeps the run that solved it.
    let saved = user.app.state.save_project_scope(
        rspice_app_services::workbench::lifecycle::project_lifecycle::SaveScope::AllDocuments,
    );
    assert!(
        matches!(
            saved,
            rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::CanonicalComplete
                | rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome::CanonicalPending(_)
        ),
        "the project saves with the plan and both runs: {saved:?}"
    );
    user.wait_for("the save", |app| {
        !rspice_app_services::workbench::lifecycle::project_lifecycle::has_unsaved_changes_fresh(
            &app.state,
        )
    });

    // The reader sets the transient's stop time on the Setup tab.
    let model = &mut user.app.state.model;
    let step = model.setup_snapshot(SetupParts::ANALYSES);
    let plan = model.sim_setup.stable_analysis_plan_mut().expect("a plan");
    let transient = plan.instances()[0].id();
    plan.edit(transient, |draft| {
        if let AnalysisDraft::Transient(setup) = draft {
            "20m".clone_into(&mut setup.stop);
        }
    })
    .expect("the stop time is edited");
    model.record_setup_change("Analyses", step);
    user.settle();

    switch_source(
        &mut user,
        ComponentType::VoltageSourcePulse,
        ComponentType::VoltageSource,
        "5",
        "",
    );
    run_to_its_end(&mut user);
    let analyses = planned(&user);
    assert!(
        matches!(analyses.as_slice(), [AnalysisDraft::Transient(setup)] if setup.stop == "20m"),
        "the edited plan runs as the reader left it: {analyses:?}"
    );
    let end = end_of_run(&user);
    assert!((end - 20e-3).abs() < 1e-6, "the run ends at {end} s");
}

/// A run leaves its cross-probe map current for the drawing it read, as the
/// drawing stands: what lends a plotted trace's colour to its wires and lets
/// a probe read the run. Preparing the run repairs its own copy of the
/// drawing, which once counted as an edit and left the map current for
/// nothing on screen.
#[test]
fn a_run_answers_for_the_drawing_it_read() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    assert!(user.app.state.model.result_mapping_is_current());
}

/// A run pressed on the drawing that fails points at what its failure
/// names: the net and the part it was attributed to are marked on the
/// sheet the reader is still on, as the Results failure banner marks them.
#[test]
fn a_failed_run_pressed_on_the_drawing_marks_what_it_names() {
    use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;
    use rspice_app_state::state::{AnalysisResult, AnalysisType};
    use rspice_results::convergence_attribution::{
        ConvergenceAttribution, ConvergenceFailureClass, ConvergenceSite, ConvergenceSiteKind,
    };

    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    // A run of the drawing as it stands, so the map that finds what a run
    // names is current.
    run_to_its_end(&mut user);
    user.app.state.workbench.run_press_route = Some(user.app.state.workbench.current_route());
    let run = user.app.state.model.simulation.start_run();
    run.lifecycle = Lifecycle::Running;
    let run_id = run.run_id;
    user.frame(Vec::new());
    let message = "TRAN failed: no DC path to ground at node out";
    let mut failed = AnalysisResult::failed(1, AnalysisType::Transient, "TRAN", message);
    let site = |name: &str, kind| ConvergenceSite {
        name: name.to_owned(),
        kind,
        residual: None,
    };
    failed.failure_attribution = Some(ConvergenceAttribution {
        class: ConvergenceFailureClass::NoDcPathToGround,
        sites: vec![
            site("out", ConvergenceSiteKind::Node),
            site("r1", ConvergenceSiteKind::Branch),
        ],
        elided_sites: 0,
        failure_message: message.to_owned(),
    });
    let run = user
        .app
        .state
        .model
        .simulation
        .retained
        .runs
        .iter_mut()
        .find(|run| run.run_id == run_id)
        .expect("the pressed run is retained");
    run.add_analysis(failed);
    run.success = false;
    run.finish_lifecycle(Lifecycle::Failed)
        .expect("a running run can fail");
    user.settle();

    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
    let (out, _) = out_wire(&user);
    let r1 = user
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "R1")
        .expect("the example draws R1")
        .id;
    let selection = &user.app.state.model.schematic.session.editor.selection;
    assert!(selection.has_wire(out), "the net the run named is marked");
    assert!(selection.has_component(r1), "so is the part");
}

/// Whether the plot draws in its own window: the window's band offers Dock.
fn plot_window_shown(user: &User) -> bool {
    user.find("Put the plot back in the dock").is_some()
}

/// The plot's band's Pop out, pressed as a hand does.
fn pop_out_the_plot(user: &mut User) {
    user.click("Show the plot in its own window");
    user.settle();
}

/// The reader closes the plot's window from its title bar: the host says so
/// for one frame.
fn close_the_plot_window(user: &mut User) {
    use rspice_app_workbench::workbench::state::workbench_session::PlotWindow;

    user.windows.insert(
        PlotWindow::viewport_id(),
        egui::ViewportInfo {
            events: vec![egui::ViewportEvent::Close],
            ..Default::default()
        },
    );
    user.frame(Vec::new());
    user.windows.clear();
    user.settle();
}

/// How many plots are drawn: each carries its band's Open in Results.
fn plots_drawn(user: &User) -> usize {
    user.named
        .iter()
        .filter(|(name, _)| name == "Open in Results")
        .count()
}

/// Popping the plot out moves it from the dock into one window of its own
/// beside the drawing, which stays the page in front and takes the stage
/// the dock's plot held, as ViVA's graph window and ADS's Data Display stand
/// beside the schematic.
#[test]
fn a_plot_popped_out_plots_in_its_own_window_and_the_drawing_takes_the_stage() {
    use rspice_app_workbench::workbench::state::workbench_session::PlotPlacement;

    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    let docked = user.expect("Schematic canvas");
    let page = plot_page(&user);

    pop_out_the_plot(&mut user);

    let workbench = &user.app.state.workbench;
    assert_eq!(workbench.plot_window.placement, PlotPlacement::Window);
    assert_eq!(workbench.workspace, Workspace::Design);
    assert!(!workbench.console_visible, "the dock gives up its plot");
    let canvas = user.expect("Schematic canvas");
    assert!(
        canvas.height() >= docked.height() + page.height() - 1.0,
        "the drawing takes the stage the plot held: {canvas:?} after {docked:?}"
    );
    assert!(plot_window_shown(&user), "the plot draws in its own window");
    assert_eq!(plots_drawn(&user), 1, "one plot, in its window alone");
}

/// Run pressed on the drawing with the plot popped out plots the new run
/// in the window where it stands and leaves the drawing in front, with the
/// keyboard where the reader had it and nothing raised in the corner.
#[test]
fn a_run_with_the_plot_popped_out_updates_its_window_and_stays_on_the_drawing() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    pop_out_the_plot(&mut user);
    let focused = user.focused.clone();

    run_to_its_end(&mut user);

    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
    assert_eq!(active_run(&user), Some(2), "the window plots the new run");
    assert!(plot_window_shown(&user));
    assert_eq!(plots_drawn(&user), 1, "and the dock does not");
    assert!(
        !user.app.state.workbench.plot_window_restore,
        "a run never asks a minimized window back"
    );
    assert_eq!(user.focused, focused, "the keyboard stays where it was");
    assert!(
        !user
            .named
            .iter()
            .any(|(name, _)| name.starts_with("Show plot:")),
        "a plot on screen raises no notice"
    );
}

/// Closing the plot's window puts the plot away, as collapsing the dock
/// does: the next run leaves it closed, the status bar states the run and
/// the window's corner offers Show plot, which opens the window again.
#[test]
fn a_closed_plot_window_stays_closed_and_the_corner_offers_the_plot() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    pop_out_the_plot(&mut user);

    close_the_plot_window(&mut user);
    assert!(!plot_window_shown(&user), "closing the window closes it");
    assert_eq!(plots_drawn(&user), 0, "and does not dock the plot");

    run_to_its_end(&mut user);

    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
    assert!(!plot_window_shown(&user), "a closed window stays closed");
    assert!(
        user.named
            .iter()
            .any(|(name, _)| name.contains("Run 2 complete")),
        "the status bar states the run"
    );
    let offer = user
        .named
        .iter()
        .find(|(name, _)| name.starts_with("Show plot:"))
        .map(|(name, _)| name.clone())
        .expect("the corner offers the run's plot");
    user.click(&offer);
    assert!(plot_window_shown(&user), "Show plot opens the window again");
    assert_eq!(plots_drawn(&user), 1);
    assert_eq!(active_run(&user), Some(2));
}

/// Probing a net with the plot in its own window shows the signal there,
/// opening a closed window and asking a minimized one back, never the dock.
#[test]
fn probing_a_net_with_the_plot_popped_out_shows_it_in_the_window() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    pop_out_the_plot(&mut user);
    close_the_plot_window(&mut user);

    probe_out_wire(&mut user);

    assert!(plot_window_shown(&user), "the probe opens the window");
    assert_eq!(plots_drawn(&user), 1, "and not the dock");
    assert!(plotted(&user, "V(out)"));
    assert!(
        !user.app.state.workbench.plot_window_restore,
        "the window's frame took the probe's ask"
    );
    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
}

/// The levels the frames set the plot's window to, oldest first, and
/// whether any of them asked to focus a window; both taken.
fn plot_window_levels(user: &mut User) -> (Vec<egui::WindowLevel>, bool) {
    use rspice_app_workbench::workbench::state::workbench_session::PlotWindow;

    let commands = std::mem::take(&mut user.commands);
    let focus = commands
        .iter()
        .any(|(_, command)| matches!(command, egui::ViewportCommand::Focus));
    let levels = commands
        .into_iter()
        .filter_map(|(id, command)| match command {
            egui::ViewportCommand::WindowLevel(level) if id == PlotWindow::viewport_id() => {
                Some(level)
            }
            _ => None,
        })
        .collect();
    (levels, focus)
}

/// A probe with the plot in its own window lifts the window in front of the
/// main window for a frame and then sets it back among the others, as
/// Virtuoso's Direct Plot raises its waveform window, and the keyboard stays
/// on the drawing; a run updates the window where it stands.
#[test]
fn a_probe_brings_the_plot_window_in_front_and_a_run_does_not() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    pop_out_the_plot(&mut user);
    let _typed = host_the_plot_window_natively(&mut user);
    plot_window_levels(&mut user);

    run_to_its_end(&mut user);
    assert_eq!(
        plot_window_levels(&mut user),
        (Vec::new(), false),
        "a run raises nothing"
    );

    let focused = user.focused.clone();
    probe_out_wire(&mut user);

    assert_eq!(
        plot_window_levels(&mut user),
        (
            vec![egui::WindowLevel::AlwaysOnTop, egui::WindowLevel::Normal],
            false
        ),
        "the probe lifts the window in front, then sets it back, and focuses nothing"
    );
    assert_eq!(user.focused, focused, "the keyboard stays where it was");
    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
}

/// A run that fails with the plot popped out leaves the window on the curves
/// it showed rather than blanking it to the failed run's card, and the main
/// window's Console tells the failure, as for any failed run.
#[test]
fn a_failed_run_leaves_the_plot_window_on_its_curves() {
    use rspice_app_state::diagnostics::{LogAnchor, LogSeverity, LogSource};
    use rspice_app_state::state::SimulationRunLifecycle as Lifecycle;

    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    pop_out_the_plot(&mut user);
    assert!(user.find("Toggle V(out) visibility").is_some());

    user.app.state.workbench.run_press_route = Some(user.app.state.workbench.current_route());
    let run = user.app.state.model.simulation.start_run();
    run.lifecycle = Lifecycle::Running;
    let failed = run.id;
    user.frame(Vec::new());
    let run = &mut user.app.state.model.simulation.retained.runs[0];
    run.success = false;
    run.finish_lifecycle(Lifecycle::Failed)
        .expect("a running run can fail");
    user.app.state.model.log_buffer.log_anchored(
        LogSeverity::Error,
        LogSource::Run,
        "Run 2 failed: timestep too small",
        Some(LogAnchor::ResultRun {
            run_sequence: failed,
        }),
    );
    user.settle();

    assert!(plot_window_shown(&user));
    assert!(
        user.find("Toggle V(out) visibility").is_some(),
        "the window still plots the last run's curve"
    );
    assert_eq!(active_run(&user), Some(1));
    assert!(
        user.app.state.workbench.console_visible,
        "the Console tells it"
    );
    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
}

/// Dock puts the plot back on the dock's Plot page under the drawing, and
/// the window goes.
#[test]
fn dock_puts_the_plot_back_under_the_drawing() {
    use rspice_app_workbench::workbench::state::workbench_session::PlotPlacement;

    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    pop_out_the_plot(&mut user);

    user.click("Put the plot back in the dock");

    assert_eq!(
        user.app.state.workbench.plot_window.placement,
        PlotPlacement::Docked
    );
    assert!(!plot_window_shown(&user));
    assert!(plot_pane_shown(&user), "the dock opens on Plot");
    assert_eq!(plots_drawn(&user), 1);
}

/// Dock pressed while Results is in front, the plot's window beside it,
/// leaves Results' dock as it was and puts the plot back under the drawing,
/// where it shows when the drawing is next in front.
#[test]
fn dock_beside_results_puts_the_plot_back_under_the_drawing() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    pop_out_the_plot(&mut user);
    user.app.state.workbench.activate(Workspace::Results);
    user.settle();
    assert!(plot_window_shown(&user));
    let results_dock = user.app.state.workbench.console_visible;

    user.click("Put the plot back in the dock");

    assert!(!plot_window_shown(&user), "the window goes");
    assert_eq!(user.app.state.workbench.workspace, Workspace::Results);
    assert_eq!(
        user.app.state.workbench.console_visible, results_dock,
        "Results' dock stays as it was"
    );
    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
    assert!(plot_pane_shown(&user), "the drawing's dock shows the plot");
    assert_eq!(plots_drawn(&user), 1);
}

/// Window ▸ Dock plot docks the plot from a window the reader closed, so the
/// way back needs no trip through the window; with the plot docked it is
/// off.
#[test]
fn window_dock_plot_docks_the_plot_from_a_closed_window() {
    use crate::workbench::commands::vocabulary::ShellCommand;

    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    let dock_plot = ShellCommand::DockPlot.key();
    assert!(
        !user.app.command_key_enabled(dock_plot),
        "the plot is docked"
    );
    pop_out_the_plot(&mut user);
    close_the_plot_window(&mut user);

    assert!(user.app.command_key_enabled(dock_plot));
    user.app.execute_command_key(dock_plot);
    user.settle();

    assert!(plot_pane_shown(&user), "the dock opens on Plot");
    assert!(!plot_window_shown(&user));
    assert!(!user.app.command_key_enabled(dock_plot));
}

/// Window ▸ Pop out plot moves the plot from the dock into a window of its
/// own, as the band's Pop out does, and the drawing stays in front; with the
/// plot there it is off and Dock plot is on.
#[test]
fn window_pop_out_plot_moves_the_plot_into_its_own_window() {
    use crate::workbench::commands::vocabulary::ShellCommand;

    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    let pop_out = ShellCommand::PopOutPlot.key();
    assert!(plot_pane_shown(&user));
    assert!(user.app.command_key_enabled(pop_out));

    user.app.execute_command_key(pop_out);
    user.settle();

    assert!(plot_window_shown(&user), "the plot draws in its own window");
    assert!(!plot_pane_shown(&user), "and leaves the dock");
    assert_eq!(plots_drawn(&user), 1);
    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
    assert!(!user.app.command_key_enabled(pop_out));
    assert!(user.app.command_key_enabled(ShellCommand::DockPlot.key()));
}

/// With the plot in its own window, Show plot closes and opens that window
/// beside a page that has no plot in its dock, as the window stands beside
/// every page; Results keeps its own dock as it was.
#[test]
fn show_plot_beside_results_closes_and_opens_the_plot_window() {
    use rspice_app_results::workbench::results::commands::ResultsCommand;

    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    pop_out_the_plot(&mut user);
    user.app.state.workbench.activate(Workspace::Results);
    user.settle();
    let results_dock = user.app.state.workbench.console_visible;
    let show_plot = ResultsCommand::ShowPlot.key();
    assert!(user.app.command_key_enabled(show_plot));

    user.app.execute_command_key(show_plot);
    user.settle();
    assert!(!plot_window_shown(&user), "Show plot closes the window");
    assert!(
        user.app.command_key_enabled(show_plot),
        "and stays on with the window closed"
    );

    user.app.execute_command_key(show_plot);
    user.settle();
    assert!(plot_window_shown(&user), "Show plot opens it again");
    assert_eq!(user.app.state.workbench.workspace, Workspace::Results);
    assert_eq!(user.app.state.workbench.console_visible, results_dock);
    assert_eq!(plots_drawn(&user), 1, "the one plot, in its window");
}

/// What is typed into the plot's window, on the frames it is drawn.
type Typed = std::rc::Rc<std::cell::RefCell<Vec<egui::Event>>>;

/// Draw the plot's window as a desktop host does, a native window with input
/// of its own, and return what is typed into it on its next frame.
fn host_the_plot_window_natively(user: &mut User) -> Typed {
    let typed = Typed::default();
    let queue = std::rc::Rc::clone(&typed);
    user.ctx.set_embed_viewports(false);
    egui::Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
        let mut input = egui::RawInput {
            viewport_id: viewport.ids.this,
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 500.0),
            )),
            events: queue.borrow_mut().drain(..).collect(),
            ..Default::default()
        };
        input.viewports.insert(
            viewport.ids.this,
            egui::ViewportInfo {
                focused: Some(true),
                ..Default::default()
            },
        );
        let _ = ctx.run_ui(input, |ui| (viewport.viewport_ui_cb)(ui));
    });
    user.settle();
    typed
}

/// A key's press and release, on the frames a window delivers them.
fn key_frames(key: egui::Key, modifiers: egui::Modifiers) -> [egui::Event; 2] {
    let event = |pressed| egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat: false,
        modifiers,
    };
    [event(true), event(false)]
}

/// Type `key` into the plot's own window.
fn type_into_the_plot_window(user: &mut User, typed: &Typed, key: egui::Key) {
    for event in key_frames(key, egui::Modifiers::NONE) {
        typed.borrow_mut().push(event);
        user.frame(Vec::new());
    }
    user.settle();
}

/// Type `key` into the main window.
fn type_into_the_main_window(user: &mut User, key: egui::Key) {
    for event in key_frames(key, egui::Modifiers::NONE) {
        user.frame(vec![event]);
    }
    user.settle();
}

fn cursors_armed(user: &User) -> bool {
    user.app
        .state
        .results
        .results
        .session
        .cursor_tool
        .is_armed()
}

fn parts_drawn(user: &User) -> usize {
    user.app.state.model.schematic.document().components.len()
}

/// Select every part of the drawing, so a Delete that reached it would take
/// them, and select a plotted trace of the shown analysis; its name.
fn select_the_drawing_and_a_trace(user: &mut User) -> String {
    use rspice_app_workbench::workbench::framework::command_registry::WorkbenchCommand;
    use rspice_results_ui::selection::SelectedResultTrace;

    user.app
        .execute_command_key(WorkbenchCommand::SelectAll.key());
    let simulation = &user.app.state.model.simulation;
    let run = simulation.active_run().expect("a run is shown");
    let analysis = simulation
        .view
        .active_analysis_idx
        .expect("an analysis is shown");
    let (waveform, name) = run.analyses[analysis]
        .waveforms
        .iter()
        .enumerate()
        .map(|(index, waveform)| (index, waveform.name.clone()))
        .find(|(_, name)| plotted(user, name))
        .expect("the analysis plots a signal");
    let selected = SelectedResultTrace::from_run_indices(run, analysis, waveform)
        .expect("the plotted signal is selectable");
    user.app.state.results.results.session.selected_trace = Some(selected);
    user.settle();
    name
}

/// Keys typed into the plot's own window act on the plot, as they act on a
/// sheet in Results: C arms or disarms the cursors and Delete hides the
/// selected trace, the drawing beside it untouched, and the main window
/// stays on the drawing. Run's key runs the plan from there too.
#[test]
fn keys_typed_into_the_plot_window_act_on_the_plot() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    pop_out_the_plot(&mut user);
    let typed = host_the_plot_window_natively(&mut user);
    let parts = parts_drawn(&user);

    let armed = cursors_armed(&user);
    type_into_the_plot_window(&mut user, &typed, egui::Key::C);
    assert_ne!(cursors_armed(&user), armed, "C arms or disarms the cursors");

    let trace = select_the_drawing_and_a_trace(&mut user);
    type_into_the_plot_window(&mut user, &typed, egui::Key::Delete);
    assert!(!plotted(&user, &trace), "Delete hides the selected trace");
    assert_eq!(
        parts_drawn(&user),
        parts,
        "and deletes no part of the drawing"
    );
    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);

    let before = user.app.state.model.simulation.retained.runs.len();
    type_into_the_plot_window(&mut user, &typed, egui::Key::F5);
    user.wait_for("the run", |app| run_has_ended(app, before));
    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
}

/// Close's key typed into the plot's window closes that window, as its
/// title bar's close button does, and leaves the main window's documents
/// as they were.
#[test]
fn close_typed_into_the_plot_window_closes_it() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    pop_out_the_plot(&mut user);
    let typed = host_the_plot_window_natively(&mut user);
    let documents = |user: &User| {
        rspice_app_workbench::workbench::chrome::document_bar::document_descriptors(&user.app.state)
            .into_iter()
            .filter(|document| document.open)
            .map(|document| document.label)
            .collect::<Vec<_>>()
    };
    let open = documents(&user);
    assert!(user.app.state.workbench.plot_window_open());

    for event in key_frames(egui::Key::W, egui::Modifiers::COMMAND) {
        typed.borrow_mut().push(event);
        user.frame(Vec::new());
    }
    user.settle();

    assert!(
        !user.app.state.workbench.plot_window_open(),
        "Close closes the plot's window"
    );
    assert_eq!(plots_drawn(&user), 0, "and does not dock the plot");
    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
    assert_eq!(
        documents(&user),
        open,
        "the main window keeps its documents"
    );
}

/// A press on the dock's Plot page gives it the window's keys, which then
/// act on the plot as on a sheet in Results; a press on the drawing takes
/// them back.
#[test]
fn the_plot_page_pressed_takes_the_plot_keys_until_the_drawing_is_pressed() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    let parts = parts_drawn(&user);
    let page = plot_page(&user);
    user.press(
        egui::pos2(page.center().x, page.center().y + 20.0),
        egui::PointerButton::Primary,
    );
    user.settle();

    let armed = cursors_armed(&user);
    type_into_the_main_window(&mut user, egui::Key::C);
    assert_ne!(cursors_armed(&user), armed, "C arms or disarms the cursors");

    let trace = select_the_drawing_and_a_trace(&mut user);
    type_into_the_main_window(&mut user, egui::Key::Delete);
    assert!(!plotted(&user, &trace), "Delete hides the selected trace");
    assert_eq!(
        parts_drawn(&user),
        parts,
        "and deletes no part of the drawing"
    );

    let canvas = user.expect("Schematic canvas");
    user.press(
        canvas.left_top() + egui::vec2(24.0, 24.0),
        egui::PointerButton::Primary,
    );
    user.settle();
    let armed = cursors_armed(&user);
    type_into_the_main_window(&mut user, egui::Key::C);
    assert_eq!(cursors_armed(&user), armed, "C is the drawing's again");
}

/// Once popped out, the plot's window is the reader's own: it stays beside
/// Results, plotting while Results shows a sheet of its own, and is still
/// there, plotting, back on the drawing.
#[test]
fn the_plot_window_stays_beside_results_on_a_sheet_of_its_own() {
    let mut user = example_project();
    user.app.state.workbench.activate(Workspace::Design);
    run_to_its_end(&mut user);
    pop_out_the_plot(&mut user);

    user.click("Open in Results");
    user.app.state.results.results.session.viewer = ResultViewer::Table;
    user.settle();

    assert_eq!(user.app.state.workbench.workspace, Workspace::Results);
    assert!(plot_window_shown(&user), "the window stays beside Results");
    assert_eq!(
        user.app.state.results.results.session.viewer,
        ResultViewer::Table,
        "Results keeps the sheet it shows"
    );
    assert!(
        user.find("Waves result viewer").is_some(),
        "the window plots the waveforms"
    );

    user.app.state.workbench.activate(Workspace::Verify);
    user.settle();
    assert!(plot_window_shown(&user), "and stays beside any other page");

    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
    assert!(
        plot_window_shown(&user),
        "and is still there on the drawing"
    );
    assert_eq!(plots_drawn(&user), 1, "the one plot, in its window");
}

#[test]
fn retained_rc_input_has_the_exact_executed_transient_settings() {
    let mut user = example_project();
    run_to_its_end(&mut user);
    let id = newest_run(&user);
    let held = user
        .app
        .state
        .model
        .simulation
        .retained
        .executed_decks
        .get(id)
        .unwrap();
    let text = held.points[0].deck.to_ascii_lowercase();
    // Preserve what was executed, including the solver's normalized
    // decimal spellings of the plan's 2 us step and 3 ms stop time.
    let tran = text
        .lines()
        .find(|l| l.starts_with(".tran "))
        .expect("transient directive");
    assert_eq!(
        tran.split_whitespace().collect::<Vec<_>>(),
        [".tran", "0.000002", "0.003"]
    );
}
