//! Initial conditions and node sets on the Options page, on the running
//! application: typed into their grids, edited and deleted where they stand,
//! refused on their cells when they name no net of the design, marked when
//! the design loses their net, written into the deck as `.IC` and `.NODESET`
//! cards, one step of the setup's Undo each, kept by a save, run by the
//! application and by the exported deck alike.

use super::engine::enable_only;
use super::pipeline::edit_the_transient;
use super::setup_page::{Page, stored_options};
use super::*;
use rspice_app_state::state::{
    Component, ComponentType, NetLabel, Point, Rotation, SimulationPage, Wire,
};
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_simulation_contract::options::NodeVoltage;

/// The RC lowpass driven by 1 V DC: R1 1k from the drive to `out`, C1 159n
/// from `out` to ground, its transient 500 µs in 1 µs steps.
pub(super) fn rc() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    enable_only(&mut app.state, &[]);
    rspice_app_state::workbench::examples::load_example(
        "RC Lowpass Filter",
        &mut app.state.model.schematic,
    );
    let drive = app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.name == "VIN")
        .expect("the drive");
    drive.kind = ComponentType::VoltageSource;
    drive.value = "1".to_owned();
    drive.params.clear();
    app.state.sync_active_schematic_to_workspace();
    edit_the_transient(&mut app.state, |draft| {
        draft.stop = "500u".to_owned();
        draft.step = "1u".to_owned();
        draft.max_step = "1u".to_owned();
    });
    app
}

/// Two inverters driving each other: `q` is 3.3 V when `qb` is low and 0 V
/// when it is high, and `qb` the same of `q`, each loaded by 1 MΩ. Both
/// states hold, and so does the balance between them at 1.65 V; which one
/// the operating point finds is what a node set decides.
fn latch() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    enable_only(&mut app.state, &[]);
    let doc = app.state.model.schematic.document_mut_for_test();
    let rail = 300;
    let mut taps = Vec::new();
    let parts = [
        (
            ComponentType::BehavioralSource,
            "B1",
            "V=1.65-1.65*tanh(10*(V(qb)-1.65))",
            "q",
        ),
        (ComponentType::Resistor, "RQ", "1meg", "q"),
        (
            ComponentType::BehavioralSource,
            "B2",
            "V=1.65-1.65*tanh(10*(V(q)-1.65))",
            "qb",
        ),
        (ComponentType::Resistor, "RQB", "1meg", "qb"),
    ];
    for ((id, x), (kind, name, value, net)) in (1_u64..).zip((100..).step_by(80)).zip(parts) {
        let mut part = Component::new(id, kind, Point::new(x, 200)).with_name_value(name, value);
        if kind == ComponentType::Resistor {
            part = part.with_rotation(Rotation::R90);
        }
        let mut pins = part
            .terminal_positions()
            .into_iter()
            .map(|(_, at)| at)
            .collect::<Vec<_>>();
        pins.sort_by_key(|at| at.y);
        let (top, bottom) = (pins[0], pins[1]);
        doc.components.push(part);
        let id = doc.wires.len() as u64 + 1;
        doc.wires
            .push(Wire::new(id, vec![top, Point::new(top.x, 120)]));
        let id = doc.net_labels.len() as u64 + 1;
        doc.net_labels
            .push(NetLabel::new(id, Point::new(top.x, 140), net));
        let id = doc.wires.len() as u64 + 1;
        doc.wires
            .push(Wire::new(id, vec![bottom, Point::new(bottom.x, rail)]));
        taps.push(Point::new(bottom.x, rail));
    }
    let id = doc.wires.len() as u64 + 1;
    doc.wires.push(Wire::new(id, taps));
    doc.components.push(Component::new(
        9,
        ComponentType::Ground,
        Point::new(100, rail + 10),
    ));
    app.state.sync_active_schematic_to_workspace();
    edit_the_transient(&mut app.state, |draft| {
        draft.stop = "1u".to_owned();
        draft.step = "10n".to_owned();
        draft.max_step = "10n".to_owned();
    });
    app
}

/// Run the plan and hand back its transient's trace of `net`, saved as
/// `V(net)` or by the net's name: its times and volts.
pub(super) fn ran(app: &mut RSpiceApp, net: &str) -> (Vec<f64>, Vec<f64>) {
    app.invalidate_simulation_preflight();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    assert!(
        preflight_blockers(app).is_empty(),
        "{:#?}",
        preflight_blockers(app)
    );
    let _ = app.queued_by_its_check();
    let _ = app.dispatch_frame();
    app.finish_the_run();
    let run = app
        .state
        .model
        .simulation
        .retained
        .runs
        .first()
        .expect("the run is retained");
    assert!(run.success, "{:?}", run.analyses);
    trace(run, net)
}

fn trace(run: &rspice_app_state::state::SimulationRun, net: &str) -> (Vec<f64>, Vec<f64>) {
    let name = format!("V({net})");
    let waves = || {
        run.analyses
            .iter()
            .flat_map(|analysis| analysis.waveforms.iter())
    };
    let wave = waves()
        .find(|wave| wave.name.eq_ignore_ascii_case(&name) || wave.name.eq_ignore_ascii_case(net))
        .unwrap_or_else(|| {
            panic!(
                "the run saves {name}: {:?}",
                waves().map(|wave| wave.name.as_str()).collect::<Vec<_>>()
            )
        });
    (
        wave.x.samples(..).collect::<Vec<f64>>(),
        wave.y.samples(..).collect::<Vec<f64>>(),
    )
}

/// One of the page's two grids: the initial conditions' on the left, the
/// node sets' on the right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grid {
    InitialConditions,
    NodeSets,
}

/// The cell announcing `label` in `grid`. The grids stand side by side, so
/// a cell left of the node sets' Node head is the initial conditions'.
fn cell(page: &Page, grid: Grid, label: &str) -> egui::Pos2 {
    let split = page
        .controls
        .iter()
        .filter(|control| control.label == "Sort by Node")
        .map(|control| control.rect.left())
        .fold(f32::NEG_INFINITY, f32::max);
    let hits = page
        .controls
        .iter()
        .filter(|control| {
            control.label == label
                && (control.rect.left() < split) == (grid == Grid::InitialConditions)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        hits.len(),
        1,
        "one cell {label:?} in the {grid:?} grid; the page announces {:?}",
        page.controls
            .iter()
            .map(|control| control.label.as_str())
            .collect::<Vec<_>>()
    );
    hits[0].rect.center()
}

/// Open the cell announcing `label` in `grid`, type `text` over it and Tab
/// off it.
fn retype_cell(page: &mut Page, grid: Grid, label: &str, text: &str) {
    let at = cell(page, grid, label);
    page.click_at(at);
    page.type_over(text);
    page.key(egui::Key::Tab);
}

/// Type `net` into `grid`'s Add node… row, then `value` into the value the
/// row opens on, as a hand adds a row.
fn add_row(page: &mut Page, grid: Grid, net: &str, value: &str) {
    retype_cell(page, grid, "Edit Node: Add node\u{2026}", net);
    page.type_over(value);
    page.key(egui::Key::Tab);
}

/// Select the row whose cell announces `label` in `grid`, and delete it with
/// the Delete key.
fn delete_row(page: &mut Page, grid: Grid, label: &str) {
    let at = cell(page, grid, label);
    page.click_at(at);
    page.key(egui::Key::Escape);
    page.key(egui::Key::Delete);
}

/// Whether a row of the page says `words`: a refused cell's reason, read
/// with its row.
fn says(page: &Page, words: &str) -> bool {
    page.controls
        .iter()
        .any(|control| control.label.contains(words))
}

/// An initial condition typed into the page's grid, its net in another case
/// than the design's, is stored as the design names the net, written into
/// the deck as `.IC V(out)=0.25` and is one step of Undo. The transient then
/// starts with the capacitor at 0.25 V and charges toward the 1 V drive as
/// `1 - 0.75·exp(-t/RC)` with RC = 159 µs.
#[test]
fn an_initial_condition_typed_on_the_options_page_starts_the_transient_there() {
    let mut page = Page::open_on(rc(), SimulationPage::Solver);
    let before = stored_options(&page.app);
    retype_cell(
        &mut page,
        Grid::InitialConditions,
        "Edit Node: Add node\u{2026}",
        "OUT",
    );
    assert_eq!(
        stored_options(&page.app),
        before,
        "a net alone is not yet a row"
    );
    page.type_over("250m");
    page.key(egui::Key::Tab);
    assert_eq!(
        page.app.state.model.sim_setup.options.initial_conditions,
        [NodeVoltage {
            net: "out".to_owned(),
            value: "250m".to_owned()
        }]
    );
    assert!(page.app.state.model.sim_setup.options.nodesets.is_empty());
    page.pass(Vec::new());
    cell(&page, Grid::InitialConditions, "Edit Node: out");
    let deck = rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
        &page.app.state.model,
    )
    .expect("the deck");
    assert!(deck.lines().any(|line| line == ".IC V(out)=0.25"), "{deck}");

    let set = stored_options(&page.app);
    page.app.execute_command_key(ids::UNDO);
    assert_eq!(
        stored_options(&page.app),
        before,
        "one Undo takes the row back"
    );
    page.app.execute_command_key(ids::REDO);
    assert_eq!(stored_options(&page.app), set);

    let (times, volts) = ran(&mut page.app, "out");
    let tau = 1e3 * 159e-9;
    let worst = times
        .iter()
        .zip(&volts)
        .map(|(t, v)| (v - (1.0 - 0.75 * (-t / tau).exp())).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        volts[0] == 0.25,
        "the transient starts at the .IC: {}",
        volts[0]
    );
    assert!(
        // 2.9e-6 V measured on this grid: linear interpolation between the
        // solver's points, which alone sit within 9.0e-7 V.
        worst < 1e-5,
        "V(out) against 1 - 0.75 exp(-t/RC): worst {worst:e} V over {} rows",
        times.len()
    );
}

/// A default plan swept over a 100-point Run Set runs. Each point's transient
/// streams its outputs, so what it writes is only known as the store writes
/// it; no ceiling of what it might write refuses the plan before it begins.
#[test]
fn a_default_plan_over_a_hundred_point_run_set_runs() {
    use rspice_simulation_contract::run_set::{RunSetDimension, RunSetDimensionKind};

    let mut app = rc_swept_over_vstart();
    let values = (0..100).map(|k| format!("{}m", 5 * k)).collect::<Vec<_>>();
    let values = values.iter().map(String::as_str).collect::<Vec<_>>();
    let axis = app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .last_mut()
        .expect("the vstart axis");
    let target = std::mem::replace(
        &mut axis.target,
        rspice_simulation_contract::run_set::AxisTarget::Variable { name: None },
    );
    *axis = RunSetDimension::new("dimension-vstart", RunSetDimensionKind::Parameter, &values);
    axis.target = target;
    ran(&mut app, "out");
    let run = app
        .state
        .model
        .simulation
        .retained
        .runs
        .first()
        .expect("the run is retained");
    assert_eq!(point_traces(run, "vstart", "out").len(), 100);
}

/// The plan's storage budget holds a Run Set to what it writes as it writes
/// it: a 1 MiB budget stops the first point's transient at the write that
/// would pass it, named as the budget and not the volume, the points not yet
/// solved are not started, as on Stop, and the rows the transient wrote stand
/// as its result, read back from the store like any other.
#[test]
fn a_run_set_stops_at_its_plans_storage_budget_keeping_what_it_wrote() {
    use rspice_app_state::workbench::app_state::diagnostic_store::run_notices::storage_stop_message;
    use rspice_simulation_contract::run_set::{RunSetDimension, RunSetDimensionKind};

    const BUDGET: u64 = 1 << 20;
    let mut app = rc_swept_over_vstart();
    let axis = app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .last_mut()
        .expect("the vstart axis");
    let target = std::mem::replace(
        &mut axis.target,
        rspice_simulation_contract::run_set::AxisTarget::Variable { name: None },
    );
    *axis = RunSetDimension::new(
        "dimension-vstart",
        RunSetDimensionKind::Parameter,
        &["0.25", "0.5", "0.75"],
    );
    axis.target = target;
    // Each point's transient writes far more than the budget holds.
    edit_the_transient(&mut app.state, |draft| {
        draft.stop = "2m".to_owned();
        draft.step = "10n".to_owned();
        draft.max_step = "10n".to_owned();
    });
    // Each point's transient starts at its own `vstart`.
    app.state.model.sim_setup.options.initial_conditions = vec![NodeVoltage {
        net: "out".to_owned(),
        value: "vstart".to_owned(),
    }];
    app.state.model.simulation.retained.disk_per_run_bytes = Some(BUDGET);

    app.invalidate_simulation_preflight();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    assert!(
        preflight_blockers(&app).is_empty(),
        "{:#?}",
        preflight_blockers(&app)
    );
    let _ = app.queued_by_its_check();
    let _ = app.dispatch_frame();
    app.finish_the_run();

    assert_eq!(
        app.state.model.simulation.execution.status,
        "Stopped: storage limit reached"
    );
    let run = app
        .state
        .model
        .simulation
        .retained
        .runs
        .first()
        .expect("the run is retained");
    let stop = run
        .results_storage_stop()
        .expect("the budget stopped the run");
    let budget = stop.budget.as_ref().expect("its budget, not its volume");
    assert_eq!(budget.budget, BUDGET);
    // What the store holds: every whole chunk up to the write that would
    // have passed the budget, and the frames that closed the segment.
    assert!(
        budget.written > BUDGET / 2 && budget.written <= BUDGET + 64 * 1024,
        "{} bytes written",
        budget.written
    );
    let point = budget.point.as_deref().expect("the point it reached it at");
    // The points share the budget and run at once: whichever writes past
    // it first is the point named.
    assert!(
        ["0.25", "0.5", "0.75"]
            .iter()
            .any(|value| point.ends_with(&format!("vstart = {value}"))),
        "{point}"
    );
    let at = stop.at.expect("the time it reached");
    assert!(at > 0.0 && at < 2e-3, "{at}");
    let message = storage_stop_message(stop);
    assert!(
        message.starts_with("Stopped at t = ")
            && message.contains(": results reached the run's 1 MiB storage limit; ")
            && message.ends_with(&format!(" written, point {point}")),
        "{message}"
    );
    let unstarted = run
        .log
        .lines()
        .iter()
        .filter(|line| {
            line.message
                .ends_with("not run: the run reached its storage limit")
        })
        .count();
    assert_eq!(unstarted, 1, "{:#?}", run.log.lines());

    // The rows of the point that reached the budget stand as its result, up
    // to where it stopped; no later point ran.
    let traces = point_traces(run, "vstart", "out");
    assert_eq!(traces.len(), 1, "{traces:?}");
    let (value, times, volts) = &traces[0];
    assert!(
        point.ends_with(&format!("vstart = {value}")),
        "{point}: {value}"
    );
    assert_eq!(times.len(), volts.len());
    assert_eq!(times.len() as u64, stop.rows);
    assert_eq!(times.last().copied(), Some(at));
    // It charges from its own starting voltage toward the 1 V drive.
    let start: f64 = value.parse().expect("a point's vstart is a number");
    assert!((volts[0] - start).abs() < 1e-6, "{}", volts[0]);
    assert!(volts.windows(2).all(|pair| pair[1] >= pair[0] - 1e-9));
}

/// The run's transient traces of `net`, one per point the run set swept
/// `variable` to: the point's value as the run set spells it, its times and
/// volts.
fn point_traces(
    run: &rspice_app_state::state::SimulationRun,
    variable: &str,
    net: &str,
) -> Vec<(String, Vec<f64>, Vec<f64>)> {
    let name = format!("V({net})");
    run.analyses
        .iter()
        .filter_map(|analysis| {
            let swept = analysis
                .provenance
                .as_ref()?
                .pvt_point()?
                .swept_values()
                .iter()
                .find(|swept| swept.name == variable)?;
            let wave = analysis.waveforms.iter().find(|wave| {
                wave.name.eq_ignore_ascii_case(&name) || wave.name.eq_ignore_ascii_case(net)
            })?;
            Some((
                swept.value.clone(),
                wave.x.samples(..).collect::<Vec<f64>>(),
                wave.y.samples(..).collect::<Vec<f64>>(),
            ))
        })
        .collect()
}

/// The RC with a design variable `vstart` of 250 mV, which the run set
/// sweeps over 0.25 V and 0.5 V.
fn rc_swept_over_vstart() -> RSpiceApp {
    use rspice_app_state::state::{DesignVariable, DesignVariableQuantity};
    use rspice_simulation_contract::run_set::{RunSetDimension, RunSetDimensionKind};

    let mut app = rc();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the test instance has a stable plan")
        .id();
    let variable = DesignVariable::new(
        "vstart",
        "250mV",
        DesignVariableQuantity::Voltage,
        "where the capacitor starts",
        None,
        true,
    )
    .expect("a valid design variable");
    app.state
        .model
        .workspace
        .content
        .add_design_variable(plan, variable)
        .expect("the plan accepts it");
    let mut axis = RunSetDimension::new(
        "dimension-vstart",
        RunSetDimensionKind::Parameter,
        &["0.25", "0.5"],
    );
    axis.target = rspice_simulation_contract::run_set::AxisTarget::Variable {
        name: Some("vstart".to_owned()),
    };
    app.state.model.sim_setup.run_set.dimensions.push(axis);
    app
}

/// An initial condition written as an expression of a design variable moves
/// with it, as Virtuoso ADE's does: the run set sweeps `vstart` over 0.25 V
/// and 0.5 V, the row holds `vstart`, the deck carries `.IC V(out)={vstart}`,
/// and each point's transient starts at its own value and charges toward the
/// 1 V drive as `1 - (1 - vstart)·exp(-t/RC)`. A name the plan defines no
/// variable for is refused in place.
#[test]
fn an_initial_condition_written_as_a_design_variable_moves_with_its_sweep() {
    let app = rc_swept_over_vstart();
    let mut page = Page::open_on(app, SimulationPage::Solver);
    let before = stored_options(&page.app);
    add_row(&mut page, Grid::InitialConditions, "out", "nosuch/2");
    assert!(
        says(&page, "nosuch is no design variable"),
        "the value's cell says why it was refused"
    );
    assert_eq!(stored_options(&page.app), before);
    retype_cell(
        &mut page,
        Grid::InitialConditions,
        "Edit Value: nosuch/2",
        "{vstart}",
    );
    assert_eq!(
        page.app.state.model.sim_setup.options.initial_conditions,
        [NodeVoltage {
            net: "out".to_owned(),
            value: "vstart".to_owned()
        }]
    );
    page.pass(Vec::new());
    cell(&page, Grid::InitialConditions, "Edit Value: vstart");
    let deck = rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
        &page.app.state.model,
    )
    .expect("the deck");
    assert!(
        deck.lines().any(|line| line == ".IC V(out)={vstart}"),
        "{deck}"
    );

    ran(&mut page.app, "out");
    let run = page
        .app
        .state
        .model
        .simulation
        .retained
        .runs
        .first()
        .expect("the run is retained");
    let points = point_traces(run, "vstart", "out");
    assert_eq!(
        points
            .iter()
            .map(|(value, _, _)| value.as_str())
            .collect::<Vec<_>>(),
        ["0.25", "0.5"],
        "one transient per point of the sweep"
    );
    let tau = 1e3 * 159e-9;
    for (value, times, volts) in points {
        let start: f64 = value.parse().expect("a number");
        let worst = times
            .iter()
            .zip(&volts)
            .map(|(t, v)| (v - (1.0 - (1.0 - start) * (-t / tau).exp())).abs())
            .fold(0.0_f64, f64::max);
        assert!(
            volts[0] == start,
            "vstart={value}: the transient starts at {}",
            volts[0]
        );
        assert!(
            worst < 1e-5,
            "vstart={value}: V(out) against 1 - (1 - vstart) exp(-t/RC): worst {worst:e} V"
        );
    }
}

/// The RC with R1 and C1 made into a block through Create hierarchy: the
/// root keeps VIN on `net1` and places the block as X1, inside which `out`
/// is the block's own net and `R1_p` its port.
pub(super) fn rc_in_a_block() -> RSpiceApp {
    in_a_block(rc(), &["R1", "C1"])
}

/// `app` with its parts `inside` made into a block, X1, and the inside of
/// the block open.
pub(super) fn in_a_block(mut app: RSpiceApp, inside: &[&str]) -> RSpiceApp {
    use rspice_app_design::workbench::app::dialogs::hierarchy::create::{
        commit_create_hierarchy, open_create_hierarchy_dialog,
    };
    let block = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .filter(|component| inside.contains(&component.name.as_str()))
        .map(|component| component.id)
        .collect::<Vec<_>>();
    for id in block {
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(id);
    }
    open_create_hierarchy_dialog(&mut app.state.design.create_hierarchy, &mut app.state.model);
    app.state.design.create_hierarchy.descend = true;
    commit_create_hierarchy(
        &mut app.state.design.create_hierarchy,
        &mut app.state.design.symbol,
        &mut app.state.model,
        &app.state.workbench,
    )
    .expect("the block is created");
    app
}

/// A net inside an instance is set as a net of the root is: typed by its
/// address or as the deck spells it. The row stores the drawn address, shows
/// and the deck names the node the engine solves, and the transient starts
/// there: V(/X1/out) at 0.25 V, charging toward the 1 V drive as
/// `1 - 0.75·exp(-t/RC)`. A port of the instance, an instance or a net the
/// design does not have, and ground inside it are refused on the cell.
#[test]
fn a_net_inside_an_instance_is_typed_by_its_address_and_starts_the_run_there() {
    let mut page = Page::open_on(rc_in_a_block(), SimulationPage::Solver);
    add_row(&mut page, Grid::InitialConditions, "/X1/out", "250m");
    assert_eq!(
        page.app.state.model.sim_setup.options.initial_conditions,
        [NodeVoltage {
            net: "/X1/out".to_owned(),
            value: "250m".to_owned()
        }]
    );
    let deck = rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
        &page.app.state.model,
    )
    .expect("the deck");
    assert!(
        deck.lines().any(|line| line == ".IC V(x1.out)=0.25"),
        "{deck}"
    );

    add_row(&mut page, Grid::NodeSets, "x1.OUT", "0.3");
    assert_eq!(
        page.app.state.model.sim_setup.options.nodesets,
        [NodeVoltage {
            net: "/X1/out".to_owned(),
            value: "0.3".to_owned()
        }],
        "the deck's spelling names the same net, stored by its address"
    );
    page.pass(Vec::new());
    cell(&page, Grid::NodeSets, "Edit Node: x1.out");
    delete_row(&mut page, Grid::NodeSets, "Edit Node: x1.out");
    let mut typed_before = "Add node\u{2026}".to_owned();
    for (typed, reason) in [
        (
            "X1.R1_p",
            "R1_p is a port of /X1: name the net it connects to",
        ),
        ("/X9/out", "No net /X9/out in "),
        ("/X1/nosuch", "No net /X1/nosuch in "),
        (
            "/X1/0",
            "/X1/0: 0 is ground, the reference every voltage is measured from",
        ),
    ] {
        retype_cell(
            &mut page,
            Grid::NodeSets,
            &format!("Edit Node: {typed_before}"),
            typed,
        );
        assert!(says(&page, reason), "{typed} is refused: {reason}");
        typed.clone_into(&mut typed_before);
    }
    assert!(page.app.state.model.sim_setup.options.nodesets.is_empty());

    // Save all keeps the net under the engine's name for it.
    let (times, volts) = ran(&mut page.app, "X1.OUT");
    let tau = 1e3 * 159e-9;
    let worst = times
        .iter()
        .zip(&volts)
        .map(|(t, v)| (v - (1.0 - 0.75 * (-t / tau).exp())).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        volts[0] == 0.25,
        "the transient starts at the .IC: {}",
        volts[0]
    );
    assert!(
        worst < 1e-5,
        "V(/X1/out) against 1 - 0.75 exp(-t/RC): worst {worst:e} V over {} rows",
        times.len()
    );
}

/// The nets the open Node cell lists under it.
fn listed(page: &Page) -> Vec<&str> {
    page.controls
        .iter()
        .filter(|control| control.role == egui::accesskit::Role::ListBoxOption)
        .map(|control| control.label.as_str())
        .collect()
}

/// An open Node cell lists the design's nets, those inside an instance by
/// their address as the deck spells it, narrowed to what is typed; an
/// instance's port is not offered. A click on one takes it, and so do the
/// arrows and Enter: either way the row stores the drawn address.
#[test]
fn a_net_inside_an_instance_is_picked_from_the_list_its_node_cell_opens() {
    let mut page = Page::open_on(rc_in_a_block(), SimulationPage::Solver);
    let at = cell(
        &page,
        Grid::InitialConditions,
        "Edit Node: Add node\u{2026}",
    );
    page.click_at(at);
    page.type_over("x1");
    page.pass(Vec::new());
    assert_eq!(
        listed(&page),
        ["x1.out"],
        "the nets inside X1, less its port"
    );
    page.click("x1.out");
    page.type_over("250m");
    page.key(egui::Key::Tab);
    assert_eq!(
        page.app.state.model.sim_setup.options.initial_conditions,
        [NodeVoltage {
            net: "/X1/out".to_owned(),
            value: "250m".to_owned()
        }]
    );

    let at = cell(&page, Grid::NodeSets, "Edit Node: Add node\u{2026}");
    page.click_at(at);
    page.type_over("OUT");
    page.pass(Vec::new());
    assert_eq!(listed(&page), ["x1.out"], "narrowed whatever the case");
    page.key(egui::Key::ArrowDown);
    page.key(egui::Key::Enter);
    page.type_over("0.3");
    page.key(egui::Key::Tab);
    assert_eq!(
        page.app.state.model.sim_setup.options.nodesets,
        [NodeVoltage {
            net: "/X1/out".to_owned(),
            value: "0.3".to_owned()
        }]
    );
    assert!(listed(&page).is_empty(), "a closed cell lists nothing");
}

/// A net the design does not have, ground, or a net already set is refused
/// where it was typed: the cell keeps the text behind the failure mark with
/// its reason, and the plan is unchanged. A value is edited where it stands,
/// and a deleted row is one step of Undo too.
#[test]
fn a_net_a_row_cannot_name_is_refused_in_place() {
    let mut page = Page::open_on(rc(), SimulationPage::Solver);
    let before = stored_options(&page.app);
    retype_cell(
        &mut page,
        Grid::InitialConditions,
        "Edit Node: Add node\u{2026}",
        "nosuch",
    );
    assert!(says(&page, "No net nosuch in "));
    retype_cell(
        &mut page,
        Grid::NodeSets,
        "Edit Node: Add node\u{2026}",
        "0",
    );
    assert!(says(&page, "0 is ground"));
    retype_cell(&mut page, Grid::NodeSets, "Edit Node: 0", "out");
    page.type_over("volts");
    page.key(egui::Key::Tab);
    assert!(
        says(&page, "volts is no design variable"),
        "a value that is neither a number nor an expression of the plan's variables is refused"
    );
    assert_eq!(stored_options(&page.app), before);

    retype_cell(&mut page, Grid::NodeSets, "Edit Value: volts", "1");
    let set = stored_options(&page.app);
    assert_ne!(set, before);
    assert_eq!(
        page.app.state.model.sim_setup.options.nodesets,
        [NodeVoltage {
            net: "out".to_owned(),
            value: "1".to_owned()
        }]
    );
    retype_cell(
        &mut page,
        Grid::NodeSets,
        "Edit Node: Add node\u{2026}",
        "out",
    );
    assert!(says(&page, "out is already set"));

    retype_cell(&mut page, Grid::NodeSets, "Edit Value: 1", "0.5");
    assert_eq!(
        page.app.state.model.sim_setup.options.nodesets[0].value, "0.5",
        "a value is edited where it stands"
    );
    let edited = stored_options(&page.app);
    let deck = rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
        &page.app.state.model,
    )
    .expect("the deck");
    assert!(
        deck.lines().any(|line| line == ".NODESET V(out)=0.5"),
        "{deck}"
    );

    page.pass(Vec::new());
    delete_row(&mut page, Grid::NodeSets, "Edit Value: 0.5");
    assert!(page.app.state.model.sim_setup.options.nodesets.is_empty());
    let deck = rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
        &page.app.state.model,
    )
    .expect("the deck");
    assert!(!deck.contains(".NODESET"), "{deck}");
    page.app.execute_command_key(ids::UNDO);
    assert_eq!(stored_options(&page.app), edited, "Undo puts the row back");
}

/// Set the latch's node sets on the page, `q` then `qb`.
fn set_latch(page: &mut Page, q: &str, qb: &str) {
    add_row(page, Grid::NodeSets, "q", q);
    add_row(page, Grid::NodeSets, "qb", qb);
    assert_eq!(
        page.app.state.model.sim_setup.options.nodesets.len(),
        2,
        "{:?}",
        page.app.state.model.sim_setup.options.nodesets
    );
}

/// Left alone, the latch's operating point is the balance at 1.65 V. Node
/// sets on `q` and `qb` send it to the state they name, either one, and the
/// transient holds it there; the rows survive a save and reopen, and the
/// exported deck run on the deck route settles in the same state.
#[test]
fn node_sets_send_the_latch_to_the_state_they_name() {
    let (_, balanced) = ran(&mut latch(), "q");
    assert!(
        (balanced[0] - 1.65).abs() < 1e-9,
        "left alone the latch balances: {}",
        balanced[0]
    );

    for (q, qb, high) in [("3.3", "0", true), ("0", "3.3", false)] {
        let mut page = Page::open_on(latch(), SimulationPage::Solver);
        set_latch(&mut page, q, qb);
        let (_, volts) = ran(&mut page.app, "q");
        let expected = if high { 3.3 } else { 0.0 };
        assert!(
            volts.iter().all(|v| (v - expected).abs() < 1e-9),
            "node sets q={q} qb={qb}: V(q) from {} to {}",
            volts[0],
            volts[volts.len() - 1]
        );

        let path = std::env::temp_dir().join(format!(
            "rspice-nodeset-{}.rspiceproj",
            uuid::Uuid::new_v4()
        ));
        rspice_app_services::workbench::lifecycle::project_lifecycle::save_native(
            &mut page.app.state,
            rspice_app_services::workbench::lifecycle::project_lifecycle::SaveScope::AllDocuments,
            &path,
            rspice_app_services::workbench::lifecycle::project_lifecycle::DestinationAuthority::UserSelected,
        )
        .expect("the project saves");
        let mut reopened = AppState::default();
        let opened = reopened.load_project_from_path(&path);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("rspiceproj.bak"));
        let mut lock = path.as_os_str().to_os_string();
        lock.push(".rspice.lock");
        let _ = std::fs::remove_file(std::path::PathBuf::from(lock));
        assert!(opened, "the saved project reopens");
        assert_eq!(
            reopened.model.sim_setup.options.nodesets,
            page.app.state.model.sim_setup.options.nodesets
        );

        let folder = std::env::temp_dir().join(format!("rspice-nodeset-{}", uuid::Uuid::new_v4()));
        let deck_path = folder.join("latch.spice");
        crate::feature_tests::code::netlist_export::export_spice(&mut page.app, &deck_path);
        let deck = std::fs::read_to_string(&deck_path).expect("the deck is written");
        assert!(
            deck.lines()
                .any(|line| line == format!(".NODESET V(q)={q}")),
            "{deck}"
        );
        let run = rspice_app_runs::simulation::controller::test_execution::run_manual_batch_at(
            &deck,
            &deck_path,
            rspice_results::run::SimulationRunLifecycle::Completed,
        );
        let _ = std::fs::remove_dir_all(&folder);
        // The deck route prepares on this thread; the next run's dispatch
        // checks nothing was.
        let _ = rspice_app_runs::simulation::controller::prepared_run::thread_preparations::take();
        let (_, exported) = trace(&run, "q");
        assert!(
            exported.iter().all(|v| (v - expected).abs() < 1e-9),
            "the exported deck: V(q) from {} to {}",
            exported[0],
            exported[exported.len() - 1]
        );
    }
}

/// A row naming a net the design no longer has carries the failure mark on
/// the page, with the reason, and refuses the run, naming the row: the engine
/// would ignore the card and start somewhere the plan does not say.
#[test]
fn a_row_naming_a_net_the_design_lost_is_marked_and_refuses_the_run() {
    let mut app = rc();
    let mut options = app.state.model.sim_setup.options.clone();
    options.nodesets.push(NodeVoltage {
        net: "gone".to_owned(),
        value: "1".to_owned(),
    });
    app.state.model.sim_setup.commit_options(&options);
    let page = Page::open_on(app, SimulationPage::Solver);
    assert!(
        says(&page, "No net gone in "),
        "the stale row says why it cannot start the run"
    );
    let mut app = page.app;
    let error = rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
        &app.state.model,
    )
    .expect_err("the deck is refused");
    assert!(
        error
            .to_string()
            .contains("Node sets gone: the design has no net gone"),
        "{error}"
    );
    app.invalidate_simulation_preflight();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    let blockers = format!("{:?}", preflight_blockers(&app));
    assert!(
        blockers.contains("the design has no net gone"),
        "{blockers}"
    );
}

/// The operating point of a kept run's first analysis that solved one, by
/// net: what From run… fills a grid from.
fn kept_operating_point(app: &RSpiceApp) -> Vec<(String, f64)> {
    let run = app
        .state
        .model
        .simulation
        .retained
        .runs
        .first()
        .expect("a kept run");
    run.analyses
        .iter()
        .find_map(|analysis| analysis.dc_op.as_ref())
        .expect("the run kept an operating point")
        .node_voltages
        .iter()
        .map(|value| (value.name.clone(), value.value))
        .collect()
}

/// From run… over the node sets lists the test's kept runs; choosing one
/// fills the grid with the operating point it solved, as rows the design
/// names, each value the point's to six significant figures, with a caption
/// naming the run. The fill is one step of Undo, and Remove all is another.
#[test]
fn from_run_fills_the_node_sets_with_a_kept_runs_operating_point() {
    let mut app = rc();
    super::engine::add_operating_point(&mut app.state);
    let _ = ran(&mut app, "out");
    let solved = kept_operating_point(&app);
    let run = app.state.model.simulation.retained.runs[0]
        .name()
        .to_owned();
    let mut page = Page::open_on(app, SimulationPage::Solver);
    let before = stored_options(&page.app);

    let at = cell(&page, Grid::NodeSets, "From run\u{2026}");
    page.click_at(at);
    page.pass(Vec::new());
    page.click(&run);
    let rows = page.app.state.model.sim_setup.options.nodesets.clone();
    assert!(!rows.is_empty(), "the grid is filled");
    assert!(
        page.app
            .state
            .model
            .sim_setup
            .options
            .initial_conditions
            .is_empty(),
        "the other grid is left alone"
    );
    let out = rows
        .iter()
        .find(|row| row.net.eq_ignore_ascii_case("out"))
        .expect("out is filled");
    let solved_out = solved
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("V(out)"))
        .expect("the point holds V(out)")
        .1;
    let filled = out.value.parse::<f64>().expect("a number");
    assert!(
        (filled - solved_out).abs() <= 5e-6 * solved_out.abs(),
        "{out:?} against {solved_out}"
    );
    assert!(out.value.len() <= 12, "no rounding noise: {out:?}");
    // The capacitor is open at DC: out sits at the 1 V drive.
    assert!((solved_out - 1.0).abs() < 1e-9, "{solved_out}");
    page.pass(Vec::new());
    let caption = format!("From {run}: {} nodes", rows.len());
    assert!(
        page.texts.contains(&caption),
        "the caption {caption:?} names the run: {:?}",
        page.texts
    );

    let filled = stored_options(&page.app);
    page.app.execute_command_key(ids::UNDO);
    assert_eq!(
        stored_options(&page.app),
        before,
        "one Undo takes the fill back"
    );
    page.app.execute_command_key(ids::REDO);
    assert_eq!(stored_options(&page.app), filled);

    page.pass(Vec::new());
    let at = cell(&page, Grid::NodeSets, "Remove all");
    page.click_at(at);
    assert!(page.app.state.model.sim_setup.options.nodesets.is_empty());
    page.app.execute_command_key(ids::UNDO);
    assert_eq!(
        stored_options(&page.app),
        filled,
        "one Undo puts them all back"
    );
}

/// A kept run that solved no operating point, a transient on its own, is
/// listed greyed with its reason, and choosing it fills nothing.
#[test]
fn a_kept_run_without_an_operating_point_is_greyed_with_its_reason() {
    let mut app = rc();
    let _ = ran(&mut app, "out");
    let run = app.state.model.simulation.retained.runs[0]
        .name()
        .to_owned();
    let mut page = Page::open_on(app, SimulationPage::Solver);
    let at = cell(&page, Grid::InitialConditions, "From run\u{2026}");
    page.click_at(at);
    page.pass(Vec::new());
    let greyed = format!("{run} (no operating point)");
    page.click(&greyed);
    assert!(
        page.app
            .state
            .model
            .sim_setup
            .options
            .initial_conditions
            .is_empty(),
        "a run with no operating point fills nothing"
    );
}

/// The filter narrows a grid to the rows whose net holds what it is given.
#[test]
fn the_filter_narrows_a_grid_to_the_nets_holding_it() {
    let mut page = Page::open_on(rc(), SimulationPage::Solver);
    add_row(&mut page, Grid::NodeSets, "out", "0.5");
    let shows_out = |page: &Page| {
        page.controls
            .iter()
            .any(|control| control.label.starts_with("Edit Node: out"))
    };
    assert!(shows_out(&page));
    page.retype("Filter node sets", "zz");
    page.pass(Vec::new());
    assert!(!shows_out(&page), "the filter hides out");
    page.retype("Filter node sets", "OU");
    page.pass(Vec::new());
    assert!(shows_out(&page), "the filter keeps out, in any case");
    assert_eq!(page.app.state.model.sim_setup.options.nodesets.len(), 1);
}

/// The operating point's bias files set to `load` and `save` (blank for
/// none), the operating point selected on the Analyses page.
fn with_op_bias(app: &mut RSpiceApp, load: &str, save: &str) {
    use rspice_app_state::simulation::plan::AnalysisDraft;
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a default state owns a stable plan");
    let id = plan
        .instances()
        .iter()
        .find(|instance| matches!(instance.draft(), AnalysisDraft::OperatingPoint(_)))
        .map(|instance| instance.id())
        .expect("the test holds an operating point");
    let (load, save) = (load.to_owned(), save.to_owned());
    plan.edit(id, |draft| {
        if let AnalysisDraft::OperatingPoint(op) = draft {
            op.bias_load = load;
            op.bias_save = save;
        }
    })
    .expect("the operating point takes its bias files");
    app.state.simulate.active_analysis_instance = Some(id);
}

/// A folder of its own for a design saved as `rc.rsch`, empty.
pub(super) fn design_folder(name: &str) -> std::path::PathBuf {
    let dir = rspice_app_state::fixture_root::canonical_temp_dir()
        .join(format!("rspice-op-bias-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the design's folder");
    dir
}

/// Save the design of `app` as the project `name` in `dir`.
pub(super) fn save_as(app: &mut RSpiceApp, dir: &std::path::Path, name: &str) {
    assert!(
        app.state
            .save_project_to_path(&dir.join(name).with_extension("rspiceproj")),
        "{:?}",
        app.state.prompt_text()
    );
}

/// The OP form's two bias-file fields, typed in, are stated in the Netlist
/// band under the analysis's .op, as the cards LTspice names them with: a
/// name holding a space quoted.
#[test]
fn the_op_forms_bias_files_reach_the_netlist() {
    let mut app = rc();
    super::engine::add_operating_point(&mut app.state);
    with_op_bias(&mut app, "", "");
    let mut page = Page::open_on(app, SimulationPage::Analyses);
    let says = |page: &Page, words: &str| page.texts.iter().any(|text| text.contains(words));
    assert!(!says(&page, ".loadbias"), "a blank field states no card");
    page.retype("Start from bias file", "start.txt");
    page.retype("Save bias to file", "solved bias.txt");
    page.pass(Vec::new());
    assert!(says(&page, ".loadbias start.txt"), "{:?}", page.texts);
    assert!(
        says(&page, ".savebias \"solved bias.txt\""),
        "{:?}",
        page.texts
    );
    let statement = page
        .app
        .simulation_controller
        .analysis_draft_directive(
            &page.app.state.model,
            page.app
                .state
                .model
                .sim_setup
                .stable_analysis_plan()
                .expect("the plan")
                .instances()
                .iter()
                .find(|instance| {
                    matches!(
                        instance.draft(),
                        rspice_app_state::simulation::plan::AnalysisDraft::OperatingPoint(_)
                    )
                })
                .expect("the operating point")
                .draft(),
        )
        .expect("the statement");
    assert_eq!(
        statement,
        ".op\n.loadbias start.txt\n.savebias \"solved bias.txt\""
    );
}

/// Choose… beside Start from bias file names the picked file from the
/// design's folder, with forward slashes, and a file elsewhere whole.
#[test]
fn choose_names_the_bias_file_from_the_designs_folder() {
    use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};
    let dir = design_folder("choose");
    let mut app = rc();
    save_as(&mut app, &dir, "rc");
    super::engine::add_operating_point(&mut app.state);
    with_op_bias(&mut app, "", "");
    let mut page = Page::open_on(app, SimulationPage::Analyses);
    let chosen = |page: &Page| {
        page.app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("the plan")
            .instances()
            .iter()
            .find_map(|instance| match instance.draft() {
                rspice_app_state::simulation::plan::AnalysisDraft::OperatingPoint(op) => {
                    Some(op.bias_load.clone())
                }
                _ => None,
            })
            .expect("the operating point")
    };

    script_next_choice(ScriptedChoice::Chose(dir.join("bias").join("start.txt")));
    page.click("Choose\u{2026}");
    page.pass(Vec::new());
    assert_eq!(chosen(&page), "bias/start.txt");

    let elsewhere = std::env::temp_dir().join("elsewhere-bias.txt");
    script_next_choice(ScriptedChoice::Chose(elsewhere.clone()));
    page.click("Choose\u{2026}");
    page.pass(Vec::new());
    assert_eq!(chosen(&page), elsewhere.display().to_string());

    script_next_choice(ScriptedChoice::Cancelled);
    page.click("Choose\u{2026}");
    page.pass(Vec::new());
    assert_eq!(
        chosen(&page),
        elsewhere.display().to_string(),
        "a cancelled pick leaves the field alone"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Save bias to file writes the solved point beside the design once the run
/// keeps it, in LTspice's layout, and names the file in the run's log. Start
/// from bias file reads that file back and the next run starts from it. A
/// file holding another kind of line is refused before the run, by its line,
/// and so is one that is not there.
#[test]
fn a_bias_file_the_app_saves_starts_the_next_run_and_a_bad_one_is_refused() {
    let dir = design_folder("app");
    let mut app = rc();
    save_as(&mut app, &dir, "rc");
    super::engine::add_operating_point(&mut app.state);
    with_op_bias(&mut app, "", "bias.txt");
    let _ = ran(&mut app, "out");
    let saved = std::fs::read_to_string(dir.join("bias.txt")).expect("the run saved its point");
    assert!(saved.starts_with("* .SAVEBIAS from circuit: "), "{saved}");
    assert!(saved.contains("\n.nodeset "), "{saved}");
    // The capacitor is open at DC: out sits at the 1 V drive.
    assert!(saved.contains(" V(out)=1"), "{saved}");
    let logged = |app: &RSpiceApp| {
        app.state
            .model
            .simulation
            .retained
            .runs
            .iter()
            .flat_map(|run| run.log.lines().iter().map(|line| line.message.clone()))
            .collect::<Vec<_>>()
    };
    assert!(
        logged(&app).iter().any(|line| {
            line.starts_with("Saved the operating point to ") && line.ends_with("bias.txt")
        }),
        "{:?}",
        logged(&app)
    );

    with_op_bias(&mut app, "bias.txt", "");
    let _ = ran(&mut app, "out");

    let refused = |app: &mut RSpiceApp| {
        app.invalidate_simulation_preflight();
        start(&mut app.state, &mut app.simulation_controller, false);
        app.settle_preflight();
        preflight_blockers(app)
            .iter()
            .map(|issue| issue.observed.clone())
            .collect::<Vec<_>>()
    };
    std::fs::write(dir.join("bias.txt"), format!("{saved}R1 a b 1k\n")).expect("spoiled");
    let blockers = refused(&mut app);
    assert!(
        blockers
            .iter()
            .any(|issue| issue.contains("bias.txt") && issue.contains("line 4")),
        "{blockers:?}"
    );
    with_op_bias(&mut app, "gone.txt", "");
    let blockers = refused(&mut app);
    assert!(
        blockers
            .iter()
            .any(|issue| issue.contains("The bias file gone.txt cannot be read")),
        "{blockers:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The latch with a SPICE directive note holding `text` on its sheet, in a
/// project not saved yet.
fn latch_with_directive(text: &str) -> RSpiceApp {
    use rspice_app_state::state::{DesignNote, DesignNoteKind};
    let mut app = latch();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .design_notes
        .push(
            DesignNote::new(
                7_002,
                Point::new(40, 400),
                DesignNoteKind::SpiceDirective,
                text,
            )
            .expect("a directive note"),
        );
    app.state.sync_active_schematic_to_workspace();
    app
}

/// A `.loadbias` card typed on the sheet is read as the operating-point
/// form's field is: its node voltages start the solve, so the latch settles
/// in the state the file names. A card naming a file that is not there
/// refuses the run, naming the file, as LTspice does.
#[test]
fn a_loadbias_card_on_the_sheet_starts_the_solve_and_a_missing_file_is_refused() {
    let dir = design_folder("sheet-card");
    std::fs::write(
        dir.join("bias.txt"),
        "* .SAVEBIAS from circuit: latch\n\n.nodeset V(q)=3.3 V(qb)=0\n",
    )
    .expect("the bias file");
    let mut app = latch_with_directive(".loadbias bias.txt");
    save_as(&mut app, &dir, "latch");
    let (_, volts) = ran(&mut app, "q");
    assert!(
        volts.iter().all(|v| (v - 3.3).abs() < 1e-9),
        "the file sends the latch high: V(q) from {} to {}",
        volts[0],
        volts[volts.len() - 1]
    );

    let mut app = latch_with_directive(".loadbias gone.txt");
    save_as(&mut app, &dir, "missing");
    let blockers = refusals(&mut app);
    assert!(
        blockers.iter().any(|issue| issue.contains("gone.txt")),
        "{blockers:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Why Run refuses the design of `app`.
fn refusals(app: &mut RSpiceApp) -> Vec<String> {
    app.invalidate_simulation_preflight();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    preflight_blockers(app)
        .iter()
        .map(|issue| issue.observed.clone())
        .collect()
}

/// A file a directive on the sheet includes by a relative name is read from
/// the project's folder. A project not saved yet has none: its run is
/// refused, and says to save it, rather than read a file of that name from
/// the folder the program was started in.
#[test]
fn an_include_on_the_sheet_is_read_from_the_projects_folder() {
    let dir = design_folder("sheet-include");
    std::fs::write(dir.join("start.inc"), ".nodeset V(q)=3.3 V(qb)=0\n").expect("the include");
    let mut app = latch_with_directive(".include start.inc");
    let blockers = refusals(&mut app);
    assert!(
        blockers.iter().any(|issue| {
            issue.contains("start.inc not found. Save the project to use a file next to it.")
        }),
        "{blockers:?}"
    );

    save_as(&mut app, &dir, "latch");
    let (_, volts) = ran(&mut app, "q");
    assert!(
        volts.iter().all(|v| (v - 3.3).abs() < 1e-9),
        "the include sends the latch high: V(q) from {} to {}",
        volts[0],
        volts[volts.len() - 1]
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The RC block with a SPICE directive note holding `text` on the block's
/// own sheet, which is the one open.
fn rc_block_with_directive(text: &str) -> RSpiceApp {
    use rspice_app_state::state::{DesignNote, DesignNoteKind};
    let mut app = rc_in_a_block();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .design_notes
        .push(
            DesignNote::new(
                7_003,
                Point::new(40, 400),
                DesignNoteKind::SpiceDirective,
                text,
            )
            .expect("a directive note"),
        );
    app.state.sync_active_schematic_to_workspace();
    app
}

/// A `.loadbias` card on a block's sheet is read for the block, as LTspice
/// reads one inside a subcircuit: its file names the block's own `out`, and
/// the transient starts with V(/X1/out) at 0.25 V. A card naming a file that
/// is not there refuses the run, naming the file.
#[test]
fn a_loadbias_card_on_a_blocks_sheet_starts_the_block_from_its_file() {
    let dir = design_folder("block-card");
    std::fs::write(
        dir.join("block.txt"),
        "* the block's start\n.ic V(out)=0.25\n",
    )
    .expect("the bias file");
    let named = |file: &str| dir.join(file).display().to_string().replace('\\', "/");
    let mut app = rc_block_with_directive(&format!(".loadbias \"{}\"", named("block.txt")));
    let (_, volts) = ran(&mut app, "X1.OUT");
    assert!(
        volts[0] == 0.25,
        "the transient starts at the file's .ic: {}",
        volts[0]
    );

    let mut app = rc_block_with_directive(&format!(".loadbias \"{}\"", named("gone.txt")));
    app.invalidate_simulation_preflight();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    let blockers = preflight_blockers(&app)
        .iter()
        .map(|issue| issue.observed.clone())
        .collect::<Vec<_>>();
    assert!(
        blockers.iter().any(|issue| issue.contains("gone.txt")),
        "{blockers:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The latch picked in the browser's way, with `bias.txt` holding the high
/// state, as decks the project keeps as text: the latch in front, starting
/// from the bias file `load` names.
fn kept_latch(load: &str) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let deck = format!(
        "* latch\nB1 q 0 V=1.65-1.65*tanh(10*(V(qb)-1.65))\nRQ q 0 1meg\n\
         B2 qb 0 V=1.65-1.65*tanh(10*(V(q)-1.65))\nRQB qb 0 1meg\n.loadbias {load}\n.op\n.end\n"
    );
    let bias = "* .SAVEBIAS from circuit: latch\n\n.nodeset V(q)=3.3 V(qb)=0\n";
    assert!(
        app.state.import_deck_files(vec![
            ("latch.cir".to_owned(), deck.into_bytes()),
            ("bias.txt".to_owned(), bias.as_bytes().to_vec()),
        ]),
        "{:?}",
        app.state.prompt_text()
    );
    app.state.model.simulation.execution.run_intent =
        rspice_app_state::state::SimulationRunIntent::ManualDeck;
    app
}

/// A deck picked with the file its `.loadbias` card names keeps that file
/// with it, and reads it there, which is all a deck in the browser reads:
/// the latch settles in the state the file names. A file the deck does not
/// keep refuses the run, naming it and saying how to use it.
#[test]
fn a_kept_decks_loadbias_card_reads_the_file_kept_with_it_and_a_missing_one_is_refused() {
    use rspice_app_runs::simulation::controller::test_execution::run_manual_deck_of;
    use rspice_simulation::results::SimulationResult;
    let app = kept_latch("bias.txt");
    let decks = &app.state.model.workspace.content.decks;
    let stored = decks[0].stored_deck().expect("kept as text");
    assert_eq!(
        (decks.len(), stored.name.as_str()),
        (1, "latch.cir"),
        "the file a .loadbias card names is the deck's, not a deck of its own"
    );
    assert_eq!(
        stored
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        ["bias.txt"]
    );
    let SimulationResult::DcOp(point) = run_manual_deck_of(&app.state) else {
        panic!("the deck solves its operating point");
    };
    let volts = |net: &str| {
        point
            .node_voltages
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(net))
            .map(|(_, volts)| *volts)
    };
    assert!(
        volts("q").is_some_and(|q| (q - 3.3).abs() < 1e-6)
            && volts("qb").is_some_and(|qb| qb.abs() < 1e-6),
        "the file sends the latch high: {:?}",
        point.node_voltages
    );

    let app = kept_latch("gone.txt");
    let refusal = rspice_app_runs::simulation::controller::SimulationController::new()
        .prepare_deck_run(&app.state)
        .expect_err("the deck keeps no gone.txt")
        .to_string();
    assert!(
        refusal.contains("The bias file gone.txt is not in this deck. Add the file to the deck"),
        "{refusal}"
    );
}
