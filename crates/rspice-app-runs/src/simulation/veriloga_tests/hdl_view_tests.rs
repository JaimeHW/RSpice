//! A Verilog and a Verilog-AMS view placed on a schematic run as the same
//! modules do in a manual deck that loads them with `.hdl`.
//!
//! The design route binds each view's project source with the sealed project
//! directive; the deck route seals each `.hdl` file. Both reach the engine as
//! one compiled runtime per module, so a run of each through the real
//! controller publishes the same traces. A discrete vector port is a bus pin
//! whose conductors are the nets the engine's boundary binds, so a bus drawn
//! between two of them runs as the deck that names those nets.

use crate::simulation::controller::SimulationController;
use crate::simulation::controller::test_execution::{
    run_generated_batch, run_generated_batches, run_manual_batch_at,
};
use crate::simulation::controller::test_host::RunTestHost;
use crate::simulation::plan::{AnalysisDraft, AnalysisKind};
use crate::state::{
    Cell, CellViewRef, ComponentType, Library, LibraryCellInstance, Point, ProjectSourceBundle,
    ProjectSourceOwner, RetainedTrace, View, ViewType,
};
use rspice_app_state::workbench::app_state::model::{
    InstanceRule, apply_compiled_interface, compile_project_bundle_receipt,
};
use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::run::SimulationRunLifecycle;

const LIBRARY: &str = "hdl";

/// A purely digital module: a register that toggles every 5 ns, IEEE
/// 1364-2005 alone.
const BLINK: &str = "`timescale 1ns/1ps\nmodule blink(q);\n    output q;\n    reg q;\n    \
                     initial q = 1'b0;\n    always #5 q = ~q;\nendmodule\n";

/// A mixed-signal module: its analog block reads its discrete input.
const LEVEL: &str = "`include \"disciplines.vams\"\n`timescale 1ns/1ps\nmodule level(d, out);\n    \
                     input d;\n    output out;\n    logic d;\n    electrical out;\n    \
                     analog V(out) <+ transition(d ? 1.0 : 0.0, 0, 1n, 1n);\nendmodule\n";

/// A purely digital counter: its two-bit output steps 0, 1, 2, 3 every
/// 5 ns.
const COUNT: &str = "`timescale 1ns/1ps\nmodule count(mode);\n    output [1:0] mode;\n    \
                     reg [1:0] mode;\n    initial mode = 2'd0;\n    \
                     always #5 mode = mode + 2'd1;\nendmodule\n";

/// A conductance its two-bit discrete input selects: 1 mS, and 2 mS more for
/// the most significant bit, 1 mS more for the least.
const MODED: &str = "`include \"disciplines.vams\"\n`timescale 1ns/1ps\n\
                     module moded(p, n, mode);\n    inout p, n;\n    input [1:0] mode;\n    \
                     electrical p, n;\n    logic mode;\n    \
                     analog I(p, n) <+ (1m + (mode[1] ? 2m : 0.0) + (mode[0] ? 1m : 0.0)) \
                     * V(p, n);\nendmodule\n";

/// A cell of `LIBRARY` whose `view_type` view owns `source` as its project
/// source, compiled, with the interface and the generated symbol that clean
/// compile gives it: the path Compile takes.
fn add_source_cell(
    state: &mut RunTestHost,
    cell: &str,
    view_type: ViewType,
    root: &str,
    source: &str,
) -> CellViewRef {
    add_cell_bundle(state, cell, view_type, |owner| {
        ProjectSourceBundle::try_new(owner, root, source, [], []).expect("a cell-view source")
    })
}

fn add_cell_bundle(
    state: &mut RunTestHost,
    cell: &str,
    view_type: ViewType,
    bundle: impl FnOnce(ProjectSourceOwner) -> ProjectSourceBundle,
) -> CellViewRef {
    if state.model.library_manager.get_library(LIBRARY).is_none() {
        state
            .model
            .library_manager
            .add_library(Library::new(LIBRARY));
    }
    let reference = CellViewRef::new(LIBRARY, cell, view_type.display_name());
    let mut view = View::new(view_type.display_name(), view_type);
    view.metadata
        .insert("veriloga.module".to_owned(), cell.to_owned());
    let mut library_cell = Cell::new(cell);
    library_cell.add_view(view);
    state
        .model
        .library_manager
        .get_library_mut(LIBRARY)
        .expect("the library")
        .add_cell(library_cell);
    let bundle = bundle(ProjectSourceOwner::cell_view(reference.clone()));
    state
        .model
        .workspace
        .content
        .project_sources
        .insert_bundle(bundle)
        .expect("one source per view");
    let bundle = state
        .model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&ProjectSourceOwner::cell_view(reference.clone()))
        .expect("the view's source");
    let receipt = compile_project_bundle_receipt(
        state.model.workspace.content.project.id(),
        bundle,
        Some(cell),
    )
    .unwrap_or_else(|diagnostics| panic!("{cell} compiles: {diagnostics:#?}"));
    let applied = apply_compiled_interface(
        &mut state.model.library_manager,
        &state.model.workspace.content.schematic_buffers,
        &reference,
        receipt.compilation.report(),
        InstanceRule::UNPLACED,
    );
    assert!(applied.wrote, "{cell}: {:?}", applied.outcome);
    assert!(
        state
            .model
            .library_manager
            .get_library(LIBRARY)
            .and_then(|library| library.get_cell(cell))
            .and_then(|cell| cell.get_view(rspice_design::symbol::generated::GENERATED_SYMBOL_VIEW))
            .is_some(),
        "{cell}'s compile drew its symbol"
    );
    reference
}

/// The point `length` out from a terminal at `at`, away from the body
/// centred on `origin`.
fn outward(at: Point, origin: Point, length: i32) -> Point {
    if (at.x - origin.x).abs() >= (at.y - origin.y).abs() {
        Point::new(at.x + (at.x - origin.x).signum() * length, at.y)
    } else {
        Point::new(at.x, at.y + (at.y - origin.y).signum() * length)
    }
}

/// Wire each of `terminals` out to a stub carrying the net label `nets`.
fn label_terminals(state: &mut RunTestHost, terminals: Vec<Point>, origin: Point, nets: &[&str]) {
    assert_eq!(terminals.len(), nets.len());
    for (at, net) in terminals.into_iter().zip(nets) {
        let outward = outward(at, origin, 20);
        state
            .model
            .schematic
            .add_wire(vec![at, outward])
            .expect("the stub commits");
        state
            .model
            .schematic
            .add_net_label(outward, (*net).to_owned());
    }
}

/// Place an instance of `reference` named `name` at `origin`, label each
/// scalar terminal with the net `nets` gives it by name, and hand back where
/// each bus pin landed, by name.
fn place(
    state: &mut RunTestHost,
    reference: &CellViewRef,
    name: &str,
    origin: Point,
    nets: &[(&str, &str)],
) -> Vec<(String, Point)> {
    let ports = rspice_design::library::metadata::metadata_ports(
        &state
            .model
            .library_manager
            .get_library(&reference.library)
            .and_then(|library| library.get_cell(&reference.cell))
            .and_then(|cell| cell.get_view(&reference.view))
            .expect("the view")
            .metadata,
    )
    .expect("the view states its ports");
    let mut binding =
        LibraryCellInstance::new(&reference.library, &reference.cell, &reference.view);
    binding.bind_interface(&ports);
    let id = state
        .model
        .schematic
        .add_library_cell_component(origin, binding);
    let component = state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the instance");
    component.name = name.to_owned();
    let (mut scalars, mut labels, mut buses) = (Vec::new(), Vec::new(), Vec::new());
    let names = component
        .library_cell
        .as_ref()
        .expect("a cell instance")
        .terminal_order
        .clone();
    for (terminal, (_, at)) in names.into_iter().zip(component.terminal_positions()) {
        if rspice_design::schematic::bus::declared_vector(&terminal).is_some() {
            buses.push((terminal, at));
            continue;
        }
        let net = nets
            .iter()
            .find(|(port, _)| port.eq_ignore_ascii_case(&terminal))
            .unwrap_or_else(|| panic!("{name}: no net for {terminal}"))
            .1;
        scalars.push(at);
        labels.push(net);
    }
    label_terminals(state, scalars, origin, &labels);
    buses
}

/// A two-terminal device of `kind`, its terminals on the nets `nets`.
fn device(
    state: &mut RunTestHost,
    kind: ComponentType,
    name: &str,
    value: &str,
    origin: Point,
    nets: &[&str],
) {
    let id = state.model.schematic.add_component(kind, origin);
    let component = state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the device");
    component.name = name.to_owned();
    component.value = value.to_owned();
    let terminals = rspice_design::schematic::component_edit::legacy_terminal_points(component);
    label_terminals(state, terminals, origin, nets);
}

/// A run set of one transient to `stop`, sampled every 0.1 ns.
fn transient(state: &mut RunTestHost, stop: &str) {
    state.model.sim_setup.run_set =
        rspice_simulation_contract::run_set::RunSetState::pvt_fixture_off();
    let plan = state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("a plan");
    for id in plan
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect::<Vec<_>>()
    {
        plan.set_enabled(id, false).expect("disable");
    }
    let (id, _) = plan.insert(AnalysisKind::Transient).expect("a transient");
    plan.edit(id, |draft| {
        let AnalysisDraft::Transient(draft) = draft else {
            unreachable!()
        };
        draft.stop = stop.into();
        draft.step = "0.1n".into();
        draft.max_step = "0.1n".into();
    })
    .expect("the transient");
}

/// The same device editor used for analog models can compile a digital
/// design. A pair of logic modules needs neither a load nor a ground symbol.
#[test]
fn two_logic_modules_run_without_a_dummy_ground_or_resistor() {
    let mut state = RunTestHost::default();
    let blink = add_source_cell(&mut state, "blink", ViewType::VerilogA, "blink.va", BLINK);
    let sink = add_source_cell(
        &mut state,
        "sink",
        ViewType::VerilogA,
        "sink.va",
        "module sink(input d); reg sampled; always @(d) sampled = d; endmodule\n",
    );
    place(&mut state, &blink, "XB", Point::new(300, 0), &[("q", "d")]);
    place(&mut state, &sink, "XS", Point::new(700, 0), &[("d", "d")]);
    transient(&mut state, "25n");
    state.sync_active_schematic_to_workspace();
    let run = run_generated_batch(state, SimulationRunLifecycle::Completed);
    let Some(AnalysisResultPayload::TransientEvents { digital_traces, .. }) =
        run.analyses[0].result_payload.as_ref()
    else {
        panic!("the transient kept no logic events");
    };
    assert!(
        digital_traces
            .iter()
            .any(|trace| trace.node_name.eq_ignore_ascii_case("d") && trace.points.len() >= 5)
    );
}

/// `blink` (a Verilog view) drives `level` (a Verilog-AMS view) on the
/// logic net `d`; `level` drives `out`, loaded by 1 kΩ. A 50 ns transient.
fn design() -> RunTestHost {
    let mut state = RunTestHost::default();
    let blink = add_source_cell(&mut state, "blink", ViewType::Verilog, "blink.v", BLINK);
    loaded_blink(state, blink)
}

fn loaded_blink(mut state: RunTestHost, blink: CellViewRef) -> RunTestHost {
    let level = add_source_cell(
        &mut state,
        "level",
        ViewType::VerilogAms,
        "level.vams",
        LEVEL,
    );
    place(&mut state, &blink, "XB", Point::new(300, 0), &[("q", "d")]);
    place(
        &mut state,
        &level,
        "XL",
        Point::new(300, 300),
        &[("d", "d"), ("out", "out")],
    );
    device(
        &mut state,
        ComponentType::Resistor,
        "R1",
        "1k",
        Point::new(700, 300),
        &["out", "0"],
    );
    device(
        &mut state,
        ComponentType::Ground,
        "GND",
        "",
        Point::new(900, 300),
        &["0"],
    );
    transient(&mut state, "50n");
    state.sync_active_schematic_to_workspace();
    state
}

/// `count` (a Verilog view) drives `moded` (a Verilog-AMS view) through the
/// bus `mode[1:0]` drawn between their bus pins; `moded` loads `p`, fed from
/// 1 V through 1 kΩ. A 25 ns transient.
fn bus_design() -> RunTestHost {
    bus_design_declared("mode[1:0]")
}

/// [`bus_design`] with the bus between the two pins declared as
/// `declaration`.
fn bus_design_declared(declaration: &str) -> RunTestHost {
    bus_design_with_counter(declaration, ViewType::Verilog, "count.v", COUNT)
}

fn bus_design_with_counter(
    declaration: &str,
    view: ViewType,
    root: &str,
    source: &str,
) -> RunTestHost {
    let mut state = RunTestHost::default();
    let count = add_source_cell(&mut state, "count", view, root, source);
    let moded = add_source_cell(
        &mut state,
        "moded",
        ViewType::VerilogAms,
        "moded.vams",
        MODED,
    );
    let (driver_at, load_at) = (Point::new(300, 0), Point::new(300, 300));
    let mut pins = place(&mut state, &count, "XC", driver_at, &[]);
    pins.extend(place(
        &mut state,
        &moded,
        "XM",
        load_at,
        &[("p", "p"), ("n", "0")],
    ));
    let [(driver, from), (load, to)] = pins.as_slice() else {
        panic!("one bus pin on each: {pins:?}");
    };
    assert_eq!((driver.as_str(), load.as_str()), ("mode[1:0]", "mode[1:0]"));
    // Out from each pin, away from its body, and joined halfway between.
    let (from_out, to_out) = (outward(*from, driver_at, 40), outward(*to, load_at, 40));
    let middle = (from.y + to.y) / 2;
    let mut route = vec![
        *from,
        from_out,
        Point::new(from_out.x, middle),
        Point::new(to_out.x, middle),
        to_out,
        *to,
    ];
    route.dedup();
    state.model.schematic.document_mut_for_test().buses.push(
        rspice_design::schematic::bus::Bus::new(
            1_000,
            route,
            Some(
                rspice_design_model::bus::BusDeclaration::parse(declaration)
                    .expect("a declaration"),
            ),
        )
        .expect("the bus"),
    );
    device(
        &mut state,
        ComponentType::VoltageSource,
        "V1",
        "1",
        Point::new(700, 0),
        &["a", "0"],
    );
    device(
        &mut state,
        ComponentType::Resistor,
        "R1",
        "1k",
        Point::new(700, 300),
        &["a", "p"],
    );
    device(
        &mut state,
        ComponentType::Ground,
        "GND",
        "",
        Point::new(900, 300),
        &["0"],
    );
    transient(&mut state, "25n");
    // The bus's bits are no saved output of their own; every quantity is
    // kept, so the run's events on them are compared too.
    state.model.sim_setup.save_policy.output_selection_mode =
        crate::state::OutputSelectionMode::SaveAll;
    state.sync_active_schematic_to_workspace();
    state
}

/// The deck the design run executes, with each project source line put
/// back as the `.hdl` line of a file holding that module, and each
/// instance naming the module by the name its source declares. `modules`
/// names each module, its file and its text.
fn manual_twin(
    executable: &str,
    directory: &std::path::Path,
    modules: &[(&str, &str, &str)],
) -> String {
    let mut deck = String::with_capacity(executable.len());
    let mut aliases = Vec::new();
    for line in executable.lines() {
        let trimmed = line.trim_start();
        if trimmed.len() > 9 && trimmed[..9].eq_ignore_ascii_case(".veriloga") {
            let alias = trimmed
                .split_whitespace()
                .last()
                .expect("the line names its module")
                .to_owned();
            let (module, file, text) = modules
                .iter()
                .find(|(module, _, _)| alias.to_ascii_lowercase().starts_with(module))
                .unwrap_or_else(|| panic!("no module for {alias}"));
            std::fs::write(directory.join(file), text).expect("write the module");
            deck.push_str(&format!(".hdl \"{file}\"\n"));
            aliases.push((alias, *module));
            continue;
        }
        deck.push_str(line);
        deck.push('\n');
    }
    for (alias, module) in aliases {
        deck = deck
            .split_inclusive(char::is_whitespace)
            .map(|token| {
                let word = token.trim_end();
                if word.eq_ignore_ascii_case(&alias) {
                    format!("{module}{}", &token[word.len()..])
                } else {
                    token.to_owned()
                }
            })
            .collect();
    }
    deck
}

/// One trace a design run published, by its node: `V(OUT)` is `OUT`.
struct Trace {
    node: String,
    x: Vec<f64>,
    y: Vec<f64>,
}

impl Trace {
    /// The sample at the first grid point at or after `seconds`.
    fn at(&self, seconds: f64) -> f64 {
        let index = self
            .x
            .iter()
            .position(|t| *t >= seconds)
            .expect("inside the run");
        self.y[index]
    }
}

/// What a design run gave, once its deck twin agreed with it.
struct Twin {
    traces: Vec<Trace>,
    /// Each digital net's committed events, by its upper-case name.
    events: Vec<(
        String,
        Vec<rspice_results::events::DigitalEventPointEvidence>,
    )>,
    /// The buses the run declared over those nets.
    buses: Vec<rspice_results::events::DigitalBusEvidence>,
    deck: String,
}

/// Run `state` through the controller and the deck the design run executes,
/// rebuilt by [`manual_twin`], through the manual-deck route; assert both
/// runs commit the same events and publish the same traces, and hand back
/// what the design run gave and the twin deck.
fn run_against_twin(state: RunTestHost, modules: &[(&str, &str, &str)]) -> Twin {
    let mut controller = SimulationController::new();
    controller
        .preflight_run_set(&state)
        .expect("the design prepares");
    let mut tasks = controller
        .consume_snapshot_for_dispatch(&state)
        .expect("the design dispatches")
        .into_tasks();
    assert_eq!(tasks.len(), 1);
    let executable = tasks
        .pop_front()
        .expect("one task")
        .executable_netlist()
        .into_owned();
    assert_eq!(
        executable
            .lines()
            .filter(|line| line
                .trim_start()
                .to_ascii_lowercase()
                .starts_with(".veriloga"))
            .count(),
        modules.len(),
        "each view binds its own sealed source:\n{executable}"
    );

    let designed = run_generated_batch(state, SimulationRunLifecycle::Completed);

    // One directory per twin: tests of one process run at once.
    static TWINS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let directory = std::env::temp_dir().join(format!(
        "rspice-hdl-view-twin-{}-{}-{}",
        std::process::id(),
        modules[0].0,
        TWINS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&directory).expect("a scratch directory");
    let deck = manual_twin(&executable, &directory, modules);
    let path = directory.join("twin.cir");
    std::fs::write(&path, &deck).expect("write the deck");
    let manual = run_manual_batch_at(&deck, &path, SimulationRunLifecycle::Completed);
    let _ = std::fs::remove_dir_all(&directory);

    // Digital nets are the event kernel's: both runs commit the same events.
    let events = |run: &crate::state::SimulationRun| match run.analyses[0].result_payload.as_ref() {
        Some(AnalysisResultPayload::TransientEvents { digital_traces, .. }) => digital_traces
            .iter()
            .map(|trace| (trace.node_name.to_ascii_uppercase(), trace.points.to_vec()))
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    let committed = events(&designed);
    assert_eq!(committed, events(&manual), "the same committed events");
    let buses = |run: &crate::state::SimulationRun| match run.analyses[0].result_payload.as_ref() {
        Some(AnalysisResultPayload::TransientEvents { digital_buses, .. }) => digital_buses.clone(),
        _ => Vec::new(),
    };
    let declared = buses(&designed);
    assert_eq!(declared, buses(&manual), "the same buses");

    // A design run names a node's trace `V(OUT)`; a manual deck's run names
    // the node itself. Both keep every point the solver accepted.
    fn traces(run: &crate::state::SimulationRun) -> Vec<(String, &RetainedTrace)> {
        run.analyses[0]
            .waveforms
            .iter()
            .map(|wave| {
                let name = wave.name.to_ascii_uppercase();
                let node = name
                    .strip_prefix("V(")
                    .and_then(|inner| inner.strip_suffix(')'))
                    .map_or_else(|| name.clone(), str::to_owned);
                (node, wave)
            })
            .collect()
    }
    let manual = traces(&manual);
    let designed = traces(&designed)
        .into_iter()
        .map(|(node, wave)| {
            let (_, manual_wave) = manual
                .iter()
                .find(|(manual_node, _)| *manual_node == node)
                .unwrap_or_else(|| panic!("the deck run publishes {node}:\n{deck}"));
            // Both routes keep every point the solver accepted, so they are
            // compared point for point.
            assert_eq!(wave.x, manual_wave.x, "{node}: the same time grid");
            assert_eq!(wave.y, manual_wave.y, "{node}: the same samples");
            Trace {
                node,
                x: wave.x.read_whole().unwrap().to_vec(),
                y: wave.y.read_whole().unwrap().to_vec(),
            }
        })
        .collect();
    Twin {
        traces: designed,
        events: committed,
        buses: declared,
        deck,
    }
}

/// Read the current through a 1 kΩ load. Its 1 V drop means the two
/// overrides produced 2 / 2000 * 1 V = 1 mA, independent of the old label.
#[test]
fn compiled_value_and_gain_drive_the_current_of_the_placed_instance() {
    const SOURCE: &str = "`include \"disciplines.vams\"\nmodule amp(p,n,out);\n\
        inout p,n,out; electrical p,n,out;\n\
        parameter real gain=1; parameter real value=500;\n\
        analog I(n,out) <+ gain / value * V(p,n);\nendmodule\n";
    let mut state = RunTestHost::default();
    let cell = add_source_cell(&mut state, "amp", ViewType::VerilogA, "amp.va", SOURCE);
    place(
        &mut state,
        &cell,
        "X1",
        Point::new(400, 300),
        &[("p", "vin"), ("n", "0"), ("out", "out")],
    );
    let instance = &mut state.model.schematic.document_mut_for_test().components[0];
    instance.value = "77".to_owned();
    instance.params = "gain=2 value=2000".to_owned();
    device(
        &mut state,
        ComponentType::VoltageSource,
        "V1",
        "1",
        Point::new(100, 300),
        &["vin", "0"],
    );
    device(
        &mut state,
        ComponentType::Resistor,
        "R1",
        "1k",
        Point::new(700, 300),
        &["out", "0"],
    );
    device(
        &mut state,
        ComponentType::Ground,
        "GND",
        "",
        Point::new(900, 300),
        &["0"],
    );
    transient(&mut state, "10n");
    state.sync_active_schematic_to_workspace();
    let twin = run_against_twin(state, &[("amp", "amp.va", SOURCE)]);
    assert!(
        twin.deck
            .lines()
            .any(|line| line.contains("value=2000") && line.contains("gain=2")),
        "{}",
        twin.deck
    );
    let out = twin
        .traces
        .iter()
        .find(|trace| trace.node == "OUT")
        .expect("V(OUT)");
    assert!(
        (out.at(9e-9) / 1000.0 - 1e-3).abs() < 1e-9,
        "{}\n{}",
        out.at(9e-9),
        twin.deck
    );
}

#[test]
fn a_systemverilog_real_nettype_doubler_runs_as_its_hdl_deck_twin() {
    const SOURCE: &str = "`timescale 1ns/1ps\npackage p; nettype real rnet; endpackage\n\
        module doubler(x, y);\n  import p::*;\n  input rnet x;\n  output rnet y;\n  \
        assign y = 2.0 * x;\nendmodule\n";
    let mut state = RunTestHost::default();
    let cell = add_source_cell(
        &mut state,
        "doubler",
        ViewType::SystemVerilog,
        "doubler.sv",
        SOURCE,
    );
    place(
        &mut state,
        &cell,
        "X1",
        Point::new(400, 300),
        &[("x", "vin"), ("y", "out")],
    );
    device(
        &mut state,
        ComponentType::VoltageSource,
        "V1",
        "0.25",
        Point::new(100, 300),
        &["vin", "0"],
    );
    device(
        &mut state,
        ComponentType::Resistor,
        "R1",
        "1k",
        Point::new(700, 300),
        &["out", "0"],
    );
    device(
        &mut state,
        ComponentType::Ground,
        "GND",
        "",
        Point::new(900, 300),
        &["0"],
    );
    transient(&mut state, "10n");
    state.sync_active_schematic_to_workspace();
    let twin = run_against_twin(state, &[("doubler", "doubler.sv", SOURCE)]);
    let out = twin
        .traces
        .iter()
        .find(|trace| trace.node == "OUT")
        .expect("V(OUT)");
    assert!(
        (out.at(9e-9) - 0.5).abs() < 1e-6,
        "{}\n{}",
        out.at(9e-9),
        twin.deck
    );
}

#[test]
fn ordered_unit_reopens_and_cancelling_a_rerun_preserves_the_first_result() {
    use crate::simulation::controller::test_execution::{
        MockExportWorkflowIo, poll_until_kept, wait_until_settled,
    };
    use rspice_design::project_sources::{ProjectSourceDependency, ProjectSourceFile};
    use rspice_simulation::project_veriloga::build_profile::{
        RootLanguage, VerilogABuildProfile, VerilogAUnitRoot,
    };

    let mut state = RunTestHost::default();
    let blink = add_cell_bundle(&mut state, "blink", ViewType::SystemVerilog, |owner| {
        let mut profile = VerilogABuildProfile::starter("blink");
        let top = "rtl/blink.v";
        profile.unit_roots = ["pkg/timing.sv", "ip/osc.sv", top]
            .into_iter()
            .map(|path| VerilogAUnitRoot {
                path: path.to_owned(),
                language: (path == top).then_some(RootLanguage::SystemVerilog),
            })
            .collect();
        let files = [
            (
                "pkg/timing.sv",
                "`timescale 1ns/1ps\npackage timing; localparam int HALF = 5; endpackage\n",
            ),
            (
                "ip/osc.sv",
                "module osc #(parameter int T=10)(output logic q);\n\
             initial q=0; always #T q=~q; endmodule\n",
            ),
        ];
        let mut bundle = ProjectSourceBundle::try_new(
            owner,
            top,
            "module blink(output wire q); import timing::*;\n\
            osc #(.T(HALF)) u(.q(q)); endmodule\n",
            files.map(|(path, text)| ProjectSourceFile::try_new(path, text).unwrap()),
            files.map(|(path, _)| ProjectSourceDependency::try_new(top, path).unwrap()),
        )
        .unwrap();
        bundle
            .add_build_profile_file(
                top,
                ProjectSourceFile::try_new(
                    ".rspice/veriloga-build.toml",
                    profile.to_toml().unwrap(),
                )
                .unwrap(),
            )
            .unwrap();
        bundle
    });
    let state = loaded_blink(state, blink);
    let reopened = super::exit_projects::save_and_reopen(&state, "ordered_unit");
    drop(state);
    let mut state = run_generated_batches(reopened, 1);
    let first = state.model.simulation.active_run().unwrap();
    assert_eq!(first.lifecycle, SimulationRunLifecycle::Completed);
    let first_id = first.run_id;
    let digest = first.analyses[0].result_data_digest();
    let Some(AnalysisResultPayload::TransientEvents { digital_traces, .. }) =
        &first.analyses[0].result_payload
    else {
        panic!("digital histories from the loaded oscillator");
    };
    let d = digital_traces
        .iter()
        .find(|trace| trace.node_name == "D")
        .unwrap();
    assert_eq!(d.points[1].value_code, 1);
    assert!((d.points[1].time_s - 5e-9).abs() < 1e-15);

    // Stop after the only task finished but before its result was polled.
    // It has nothing left to cancel, so both complete results are kept.
    let io = MockExportWorkflowIo::default();
    let mut controller = SimulationController::new();
    controller.preflight_run_set(&state).unwrap();
    controller.start_simulation(&mut state);
    wait_until_settled(&controller);
    state.model.simulation.request_abort_active_run().unwrap();
    let late = state.model.simulation.execution.abort_request.unwrap();
    controller.update(&mut state, &io);
    poll_until_kept(&mut controller, &mut state, &io);
    let history = &state.model.simulation.retained;
    let completed = history.run_by_stable_id(late.run_id).unwrap();
    assert_ne!(late.run_id, first_id);
    assert_eq!(completed.lifecycle, SimulationRunLifecycle::Completed);
    assert!(completed.success);
    assert_eq!(completed.analyses.len(), 1);
    assert!(completed.analyses[0].success);
    assert_eq!(
        history.run_by_stable_id(first_id).unwrap().analyses[0].result_data_digest(),
        digest
    );

    // Hold the task before it solves so Stop always reaches an unfinished
    // rerun, even on a fast machine with the unit already compiled.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let pool = rspice_simulation::runner::TestTaskPool::new(1);
        let hold = pool.hold();
        controller.solve_tasks_in(&pool);
        controller.preflight_run_set(&state).unwrap();
        controller.start_simulation(&mut state);
        assert!(controller.is_running());
        state.model.simulation.request_abort_active_run().unwrap();
        let cancelled = state.model.simulation.execution.abort_request.unwrap();
        controller.update(&mut state, &io);
        drop(hold);
        wait_until_settled(&controller);
        poll_until_kept(&mut controller, &mut state, &io);
        let history = &state.model.simulation.retained;
        let aborted = history.run_by_stable_id(cancelled.run_id).unwrap();
        assert_eq!(aborted.lifecycle, SimulationRunLifecycle::Aborted);
        assert_ne!(cancelled.run_id, first_id);
        assert_ne!(cancelled.run_id, late.run_id);
        assert!(!aborted.success);
        // A stopped transient may retain a prefix under the current save policy.
        assert!(
            aborted
                .analyses
                .iter()
                .all(|a| !a.success && !a.is_live_partial())
        );
    }
    let history = &state.model.simulation.retained;
    let kept = history.run_by_stable_id(first_id).unwrap();
    assert_eq!(kept.lifecycle, SimulationRunLifecycle::Completed);
    assert_eq!(kept.analyses[0].result_data_digest(), digest);
}

/// A purely digital Verilog module and a Verilog-AMS module, placed from
/// their project views, run on the digital event kernel and the analog
/// solver exactly as the same modules do when a manual deck loads them with
/// `.hdl`: the same events on the logic net, and every published trace
/// equal, sample for sample.
#[test]
fn verilog_and_verilog_ams_views_run_as_their_hdl_deck_twin() {
    let twin = run_against_twin(
        design(),
        &[("blink", "blink.v", BLINK), ("level", "level.vams", LEVEL)],
    );
    // `blink`'s register toggles on the event kernel: ten edges in 50 ns.
    let edges = twin
        .events
        .iter()
        .find(|(node, _)| node == "D")
        .map_or(0, |(_, points)| points.len());
    assert!(edges > 5, "{:?}", twin.events);
    let out = twin
        .traces
        .iter()
        .find(|trace| trace.node == "OUT")
        .expect("V(OUT)");
    // `blink` is low for its first 5 ns, then high for the next 5 ns.
    assert!(out.at(4e-9).abs() < 1e-6, "{}", out.at(4e-9));
    assert!((out.at(9e-9) - 1.0).abs() < 1e-6, "{}", out.at(9e-9));
}

/// A two-bit discrete port is a bus pin whose two conductors are the nets
/// the engine binds, most significant first: a counter's `mode[1:0]` drawn
/// to a conductance's `mode[1:0]` runs bit for bit as the deck that names
/// `mode#1` and `mode#0` on both instance cards, and the conductance reads
/// each bit at its own weight. Each bit publishes its `D()` history on both
/// routes, and the two ports meeting on those bits declare them as one bus,
/// named by its net.
#[test]
fn a_bus_between_discrete_vector_pins_runs_as_its_deck_twin() {
    let Twin {
        traces,
        events,
        buses,
        deck,
    } = run_against_twin(
        bus_design(),
        &[("count", "count.v", COUNT), ("moded", "moded.vams", MODED)],
    );
    let cards = deck
        .lines()
        .filter(|line| line.starts_with("XC ") || line.starts_with("XM "))
        .collect::<Vec<_>>();
    assert_eq!(
        cards,
        ["XC mode#1 mode#0 count", "XM p 0 mode#1 mode#0 moded"],
        "{deck}"
    );
    let p = traces.iter().find(|trace| trace.node == "P").expect("V(P)");
    // V(p) = 1 / (1 + 1 kΩ · G): mode 0 is 1 mS, 1 is 2 mS, 2 is 3 mS, 3 is
    // 4 mS. A swapped bit order would read 3 mS at mode 1.
    for (seconds, mode) in [(3e-9, 0.0), (8e-9, 1.0), (13e-9, 2.0), (18e-9, 3.0)] {
        let expected = 1.0 / (2.0 + mode);
        assert!(
            (p.at(seconds) - expected).abs() < 1e-6,
            "at {seconds}: {} against {expected}",
            p.at(seconds)
        );
    }
    // The counter's bits as its two event nets commit them: bit 0 toggles
    // every 5 ns and bit 1 every 10 ns, from 0.
    let bit = |name: &str| {
        events
            .iter()
            .find(|(node, _)| node == name)
            .unwrap_or_else(|| panic!("no D({name}) in {events:?}"))
            .1
            .iter()
            .map(|point| (point.time_s, point.value_code))
            .collect::<Vec<_>>()
    };
    for (name, expected) in [
        (
            "MODE#0",
            &[
                (0.0, 0),
                (5e-9, 1),
                (10e-9, 0),
                (15e-9, 1),
                (20e-9, 0),
                (25e-9, 1),
            ][..],
        ),
        ("MODE#1", &[(0.0, 0), (10e-9, 1), (20e-9, 0)][..]),
    ] {
        let history = bit(name);
        assert_eq!(history.len(), expected.len(), "{name}: {history:?}");
        for ((time, code), (want_time, want_code)) in history.iter().zip(expected) {
            assert!((time - want_time).abs() < 1e-15, "{name}: {history:?}");
            assert_eq!(code, want_code, "{name}: {history:?}");
        }
    }
    // The bus is the net the two ports meet on, named as the net is.
    assert!(buses.iter().all(|bus| bus.coding.is_unstated()));
    assert_eq!(
        buses
            .iter()
            .map(|bus| (bus.name.as_str(), bus.msb, bus.lsb, bus.members.clone()))
            .collect::<Vec<_>>(),
        [("MODE", 1, 0, vec!["MODE#1".to_owned(), "MODE#0".to_owned()])],
        "one bus over both bits, most significant first"
    );
}

#[test]
fn sv_word_keeps_its_sign_and_declared_high_bit_on_a_reopened_bus() {
    const SOURCE: &str = "`timescale 1ns/1ps\nmodule count(output logic signed [1:0] mode);\n\
        initial mode = 0;\n    always #5 mode = mode + 2'd1;\nendmodule\n";
    let state = bus_design_with_counter("m[0:1]", ViewType::SystemVerilog, "count.sv", SOURCE);
    let reopened = super::exit_projects::save_and_reopen(&state, "sv_word");
    let modules = [
        ("count", "count.sv", SOURCE),
        ("moded", "moded.vams", MODED),
    ];
    let before = run_against_twin(state, &modules);
    let after = run_against_twin(reopened, &modules);
    assert_eq!(before.buses, after.buses);
    assert_eq!(before.events, after.events);
    let [bus] = after.buses.as_slice() else {
        panic!("one bus on the drawing: {:?}", after.buses);
    };
    assert_eq!(
        bus.coding,
        rspice_results::events::WordCoding::TwosComplement
    );
    assert_eq!((bus.msb, bus.lsb), (0, 1));
    assert_eq!(bus.members, ["M#0", "M#1"]);
    // The signed counter's -2 (10) is still two physical bits. The
    // Verilog-AMS load reads the high bit on M#0 as an extra 2 mS.
    let p = after.traces.iter().find(|trace| trace.node == "P").unwrap();
    assert!((p.at(13e-9) - 0.25).abs() < 1e-6);
}

/// A bus joins the vector pins it is drawn to by width, bit for bit in the
/// order each declares, whatever the bus is called, as Virtuoso joins an
/// instance terminal to whatever net is wired to it. `m[1:0]` between two
/// `mode[1:0]` pins carries the counter's bits to the load most significant
/// first; `m[0:1]` carries them too, its first-declared bit `m[0]` on the
/// pins' most significant bit.
#[test]
fn a_bus_joins_the_vector_pins_it_meets_by_width_whatever_its_name() {
    for (declaration, expected, msb, lsb) in [
        (
            "m[1:0]",
            ["XC m#1 m#0 count", "XM p 0 m#1 m#0 moded"],
            "M#1",
            "M#0",
        ),
        (
            "m[0:1]",
            ["XC m#0 m#1 count", "XM p 0 m#0 m#1 moded"],
            "M#0",
            "M#1",
        ),
    ] {
        let Twin {
            traces,
            events,
            deck,
            ..
        } = run_against_twin(
            bus_design_declared(declaration),
            &[("count", "count.v", COUNT), ("moded", "moded.vams", MODED)],
        );
        let cards = deck
            .lines()
            .filter(|line| line.starts_with("XC ") || line.starts_with("XM "))
            .collect::<Vec<_>>();
        assert_eq!(cards, expected, "{declaration}:\n{deck}");
        // The load sees the counter's value: a bit order swapped on one pin
        // would read 3 mS at mode 1.
        let p = traces.iter().find(|trace| trace.node == "P").expect("V(P)");
        for (seconds, mode) in [(3e-9, 0.0), (8e-9, 1.0), (13e-9, 2.0), (18e-9, 3.0)] {
            let expected = 1.0 / (2.0 + mode);
            assert!(
                (p.at(seconds) - expected).abs() < 1e-6,
                "{declaration} at {seconds}: {} against {expected}",
                p.at(seconds)
            );
        }
        // The bus bit on the pins' most significant bit toggles every 10 ns,
        // the one on their least significant bit every 5 ns.
        let toggles = |name: &str| {
            events
                .iter()
                .find(|(node, _)| node == name)
                .unwrap_or_else(|| panic!("{declaration}: no D({name}) in {events:?}"))
                .1
                .iter()
                .filter(|point| point.time_s > 0.0)
                .map(|point| point.time_s)
                .collect::<Vec<_>>()
        };
        let edges = |times: Vec<f64>, period: f64| {
            times.len() == (25e-9 / period) as usize
                && times
                    .iter()
                    .enumerate()
                    .all(|(k, time)| (time - (k + 1) as f64 * period).abs() < 1e-15)
        };
        assert!(
            edges(toggles(msb), 10e-9),
            "{declaration}: {msb} {:?}",
            toggles(msb)
        );
        assert!(
            edges(toggles(lsb), 5e-9),
            "{declaration}: {lsb} {:?}",
            toggles(lsb)
        );
    }
}

/// A bus of another width than the vector pins it meets is refused before
/// anything runs, with both widths named, as the design check words it.
#[test]
fn a_bus_of_another_width_than_its_pins_is_refused_with_both_widths() {
    let state = bus_design_declared("m[2:0]");
    let mut controller = SimulationController::new();
    let error = controller
        .preflight_run_set(&state)
        .expect_err("a three-bit bus on two-bit pins cannot be wired");
    let message = error.message();
    for pin in ["XC", "XM"] {
        assert!(
            message.contains(&format!(
                "Terminal mode[1:0] of {pin} declares mode[1:0] (2 bits) but the bus it meets \
                 declares m[2:0] (3 bits)"
            )),
            "{error}"
        );
    }
}

/// Each net's kind as the rail and the net inspector read it: from the
/// configured design, before anything has run.
fn net_kinds(state: &RunTestHost) -> Vec<(String, String)> {
    let model = &state.model;
    let projection = model
        .workspace
        .design_projection(
            &model.library_manager,
            &model.workspace.content.active_view,
            &model.schematic,
        )
        .expect("the design resolves");
    rspice_design::connectivity::summary::projection_nets(
        model.library_manager.catalog(),
        &projection,
        &model.workspace.content.active_view.key(),
    )
    .iter()
    .map(|net| (net.name.to_ascii_lowercase(), net.kind_label().into_owned()))
    .collect()
}

/// A net's kind is known before a run, by the rule the engine plans its
/// converters with: two module ports meeting with nothing else are a logic
/// net, a bus between two discrete vector pins is a logic net per bit, and an
/// electrical terminal on a logic net makes it a net the engine converts.
#[test]
fn a_net_reads_its_kind_before_a_run() {
    let mut state = design();
    let kinds = net_kinds(&state);
    let kind = |kinds: &[(String, String)], name: &str| {
        kinds
            .iter()
            .find(|(net, _)| net == name)
            .map(|(_, kind)| kind.clone())
            .unwrap_or_else(|| panic!("no net {name} in {kinds:?}"))
    };
    assert_eq!(kind(&kinds, "d"), "logic", "{kinds:?}");
    assert_eq!(kind(&kinds, "out"), "electrical", "{kinds:?}");

    device(
        &mut state,
        ComponentType::Resistor,
        "R2",
        "1k",
        Point::new(700, 0),
        &["d", "0"],
    );
    state.sync_active_schematic_to_workspace();
    let kinds = net_kinds(&state);
    assert_eq!(kind(&kinds, "d"), "mixed (converter at run)", "{kinds:?}");

    let mut state = bus_design();
    let kinds = net_kinds(&state);
    assert_eq!(kind(&kinds, "mode#1"), "logic", "{kinds:?}");
    assert_eq!(kind(&kinds, "mode#0"), "logic", "{kinds:?}");
    assert_eq!(kind(&kinds, "p"), "electrical", "{kinds:?}");

    // A bus pin nothing reaches is a logic pin that is not connected, as
    // the design check words it, not a net with a converter on it.
    let moded = CellViewRef::new(LIBRARY, "moded", ViewType::VerilogAms.display_name());
    let open = place(
        &mut state,
        &moded,
        "XO",
        Point::new(900, 300),
        &[("p", "p"), ("n", "0")],
    );
    assert_eq!(open.len(), 1, "{open:?}");
    state.sync_active_schematic_to_workspace();
    let added: Vec<_> = net_kinds(&state)
        .into_iter()
        .filter(|net| !kinds.contains(net))
        .collect();
    assert_eq!(
        added
            .iter()
            .map(|(_, kind)| kind.as_str())
            .collect::<Vec<_>>(),
        ["logic · not connected"],
        "{added:?}"
    );
}

/// Make what `state` has drawn the schematic of the cell `cell` of
/// `LIBRARY`, and start a fresh drawing for the sheet that places it. Hands
/// back the master's reference and its drawing.
fn take_master(
    state: &mut RunTestHost,
    cell: &str,
) -> (
    CellViewRef,
    rspice_design::schematic::document::SchematicDocument,
) {
    let reference = CellViewRef::new(LIBRARY, cell, "schematic");
    let mut library_cell = Cell::new(cell);
    library_cell.add_view(View::new("schematic", ViewType::Schematic));
    state
        .model
        .library_manager
        .get_library_mut(LIBRARY)
        .expect("the library")
        .add_cell(library_cell);
    let master = std::mem::take(&mut state.model.schematic);
    let drawing = master.document().clone();
    state
        .model
        .workspace
        .insert_schematic_editor(reference.key(), master);
    (reference, drawing)
}

/// Place the schematic master `reference`, whose interface is `ports`, as
/// `name` at `origin`; hand back each pin's name and where it landed.
fn place_master(
    state: &mut RunTestHost,
    reference: &CellViewRef,
    ports: &[&str],
    name: &str,
    origin: Point,
) -> Vec<(String, Point)> {
    let mut binding =
        LibraryCellInstance::new(&reference.library, &reference.cell, &reference.view);
    binding.bind_interface(
        &ports
            .iter()
            .map(|port| rspice_design_model::port::PortSpec {
                name: (*port).to_owned(),
                direction: rspice_design_model::port::PortDirection::In,
            })
            .collect::<Vec<_>>(),
    );
    let id = state
        .model
        .schematic
        .add_library_cell_component(origin, binding);
    let component = state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the instance");
    component.name = name.to_owned();
    let order = component
        .library_cell
        .as_ref()
        .expect("a cell instance")
        .terminal_order
        .clone();
    order
        .into_iter()
        .zip(component.terminal_positions())
        .map(|(pin, (_, at))| (pin, at))
        .collect()
}

/// A bus `declaration` drawn from `from` to `to`, out from each end's body
/// and joined halfway.
fn draw_bus(
    state: &mut RunTestHost,
    id: u64,
    declaration: &str,
    (from, from_body): (Point, Point),
    (to, to_body): (Point, Point),
) {
    let (from_out, to_out) = (outward(from, from_body, 40), outward(to, to_body, 40));
    let middle = (from.y + to.y) / 2;
    let mut route = vec![
        from,
        from_out,
        Point::new(from_out.x, middle),
        Point::new(to_out.x, middle),
        to_out,
        to,
    ];
    route.dedup();
    state.model.schematic.document_mut_for_test().buses.push(
        rspice_design::schematic::bus::Bus::new(
            id,
            route,
            Some(
                rspice_design_model::bus::BusDeclaration::parse(declaration)
                    .expect("a declaration"),
            ),
        )
        .expect("the bus"),
    );
}

/// Each net's kind as the rail and the net inspector read it with the sheet
/// open at the occurrence the workspace is on.
fn occurrence_kinds(state: &RunTestHost) -> Vec<(String, String)> {
    let model = &state.model;
    let projection = model
        .workspace
        .design_projection(
            &model.library_manager,
            &model.workspace.content.active_view,
            &model.schematic,
        )
        .expect("the design resolves");
    rspice_design::connectivity::summary::occurrence_nets(
        model.library_manager.catalog(),
        &projection,
        model
            .workspace
            .content
            .active_occurrence()
            .expect("an open document"),
    )
    .iter()
    .map(|net| (net.name.to_ascii_lowercase(), net.kind_label().into_owned()))
    .collect()
}

/// An interface port's net reads what it joins through the instance pin
/// above it, and a placed schematic's vector pin reads each bit's kind
/// inside: `wrap` passes its port `en` to `level`'s logic input, and `blink`
/// drives `en` from the top, so `en` is one logic net of two module ports, as
/// the flattened deck runs it, not a lone port the engine converts. `wrapv`
/// passes its bus port `mode[1:0]` to `moded`, so `count`'s bus to it is a
/// logic net per bit at the top, and inside, each bit of `mode` is too.
#[test]
fn a_port_net_reads_the_kind_it_joins_through_the_instance_above() {
    let mut state = RunTestHost::default();
    let blink = add_source_cell(&mut state, "blink", ViewType::Verilog, "blink.v", BLINK);
    let level = add_source_cell(
        &mut state,
        "level",
        ViewType::VerilogAms,
        "level.vams",
        LEVEL,
    );
    let count = add_source_cell(&mut state, "count", ViewType::Verilog, "count.v", COUNT);
    let moded = add_source_cell(
        &mut state,
        "moded",
        ViewType::VerilogAms,
        "moded.vams",
        MODED,
    );

    // wrap: the port en on level's d.
    place(
        &mut state,
        &level,
        "XL",
        Point::new(300, 300),
        &[("d", "en"), ("out", "out")],
    );
    device(
        &mut state,
        ComponentType::Port,
        "P1",
        "en",
        Point::new(0, 300),
        &["en"],
    );
    let (wrap, wrap_drawing) = take_master(&mut state, "wrap");

    // wrapv: the bus port mode[1:0] on moded's bus pin.
    let moded_at = Point::new(300, 300);
    let pins = place(
        &mut state,
        &moded,
        "XM",
        moded_at,
        &[("p", "p"), ("n", "0")],
    );
    let [(_, moded_pin)] = pins.as_slice() else {
        panic!("one bus pin: {pins:?}");
    };
    let port_at = Point::new(0, 0);
    let id = state
        .model
        .schematic
        .add_component(ComponentType::Port, port_at);
    let port = state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the port");
    port.name = "P1".to_owned();
    port.value = "mode[1:0]".to_owned();
    let port_pin = rspice_design::schematic::component_edit::legacy_terminal_points(port)[0];
    draw_bus(
        &mut state,
        1_000,
        "mode[1:0]",
        (port_pin, port_at),
        (*moded_pin, moded_at),
    );
    let (wrapv, wrapv_drawing) = take_master(&mut state, "wrapv");

    // The top: blink drives wrap's en on d; count drives wrapv over mode[1:0].
    place(&mut state, &blink, "XB", Point::new(300, 0), &[("q", "d")]);
    let wrap_at = Point::new(300, 300);
    let pins = place_master(&mut state, &wrap, &["en"], "XW", wrap_at);
    label_terminals(
        &mut state,
        pins.iter().map(|(_, at)| *at).collect(),
        wrap_at,
        &["d"],
    );
    let count_at = Point::new(900, 0);
    let pins = place(&mut state, &count, "XC", count_at, &[]);
    let [(_, count_pin)] = pins.as_slice() else {
        panic!("one bus pin: {pins:?}");
    };
    let wrapv_at = Point::new(900, 300);
    let pins = place_master(&mut state, &wrapv, &["mode[1:0]"], "XV", wrapv_at);
    let [(_, wrapv_pin)] = pins.as_slice() else {
        panic!("one bus pin: {pins:?}");
    };
    draw_bus(
        &mut state,
        2_000,
        "mode[1:0]",
        (*count_pin, count_at),
        (*wrapv_pin, wrapv_at),
    );
    state.sync_active_schematic_to_workspace();

    let kind = |kinds: &[(String, String)], name: &str| {
        kinds
            .iter()
            .find(|(net, _)| net == name)
            .map(|(_, kind)| kind.clone())
            .unwrap_or_else(|| panic!("no net {name} in {kinds:?}"))
    };
    let kinds = net_kinds(&state);
    assert_eq!(kind(&kinds, "d"), "logic", "{kinds:?}");
    // Each bit of count's bus meets moded's bit inside wrapv: logic, not a
    // module port alone on a node.
    assert_eq!(kind(&kinds, "mode#1"), "logic", "{kinds:?}");
    assert_eq!(kind(&kinds, "mode#0"), "logic", "{kinds:?}");
    let top = state.model.workspace.content.active_view.clone();

    // Inside XW, en alone is one module port; at this occurrence it is the
    // top's d.
    let top_drawing = state.model.schematic.document().clone();
    for (instance, master, drawing, nets) in [
        ("XW", &wrap, &wrap_drawing, &["en"][..]),
        ("XV", &wrapv, &wrapv_drawing, &["mode#1", "mode#0"][..]),
    ] {
        state.model.workspace.descend_into(
            instance.to_owned(),
            master.clone(),
            ViewType::Schematic,
        );
        state.model.schematic = crate::state::SchematicState::default();
        *state.model.schematic.document_mut_for_test() = drawing.clone();
        let alone = net_kinds(&state);
        let joined = occurrence_kinds(&state);
        for net in nets {
            assert_eq!(kind(&alone, net), "mixed (converter at run)", "{alone:?}");
            assert_eq!(kind(&joined, net), "logic", "{joined:?}");
        }
        state
            .model
            .workspace
            .open_as_root(top.clone(), ViewType::Schematic);
        state.model.schematic = crate::state::SchematicState::default();
        *state.model.schematic.document_mut_for_test() = top_drawing.clone();
    }
}

/// A Verilog-A view that writes, in each analysis it takes part in, the
/// temperature it runs at, in degrees Celsius, to `log.txt`, opened `"w"`.
const LOGGER: &str = "`include \"disciplines.vams\"\nmodule logger(p);\n    inout p;\n    \
                      electrical p;\n    integer fd;\n    analog begin\n        \
                      @(initial_step) begin\n            fd = $fopen(\"log.txt\", \"w\");\n            \
                      $fdisplay(fd, \"%g\", $temperature - 273.15);\n        end\n        \
                      I(p) <+ V(p) / 1k;\n    end\nendmodule\n";

/// `logger` on a 1 V supply, run as a 1 ns transient at each of
/// `temperatures`, its schematic saved in `directory`, where its relative
/// HDL file paths resolve.
fn logged(directory: &std::path::Path, temperatures: &[&str]) -> RunTestHost {
    use rspice_simulation_contract::run_set::{RunSetDimension, RunSetDimensionKind};

    let mut state = RunTestHost::default();
    let logger = add_source_cell(
        &mut state,
        "logger",
        ViewType::VerilogA,
        "logger.va",
        LOGGER,
    );
    place(&mut state, &logger, "XL", Point::new(300, 0), &[("p", "s")]);
    device(
        &mut state,
        ComponentType::VoltageSourceAc,
        "V1",
        "1",
        Point::new(700, 0),
        &["s", "0"],
    );
    device(
        &mut state,
        ComponentType::Ground,
        "GND",
        "",
        Point::new(900, 0),
        &["0"],
    );
    transient(&mut state, "1n");
    state.model.sim_setup.run_set.dimensions = vec![RunSetDimension::new(
        "fixture-temperature",
        RunSetDimensionKind::Temperature,
        temperatures,
    )];
    state.model.schematic.session.current_file = Some(directory.join("logged.rsch"));
    state.sync_active_schematic_to_workspace();
    state
}

/// A scratch directory a design is saved in.
fn run_directory() -> std::path::PathBuf {
    let directory = rspice_app_state::fixture_root::canonical_temp_dir()
        .join(format!("rspice-hdl-run-files-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("a scratch run directory");
    directory
}

/// LRM 2.4 section 9.5.1.1: a file one analysis of a run opened in a write
/// mode, a later analysis that opens it in that mode appends to. Each point
/// of a Run Set is an analysis of the one run, so a three-point Run Set
/// leaves all three points' lines, in point order, not the last point's,
/// beside the saved schematic, as its Touchstone export is written.
#[test]
fn a_run_set_leaves_every_points_line_in_a_file_each_point_opens() {
    let directory = run_directory();
    let run = run_generated_batch(
        logged(&directory, &["-40", "27", "125"]),
        SimulationRunLifecycle::Completed,
    );
    assert_eq!(run.analyses.len(), 3);
    assert_eq!(
        std::fs::read_to_string(directory.join("log.txt")).expect("the run wrote log.txt"),
        "-40\n27\n125\n"
    );
}

/// A second run is another run: its first analysis empties the file the
/// first run wrote, as a second `rspice run` of a deck does.
#[test]
fn a_second_run_starts_the_file_over() {
    let directory = run_directory();
    let state = run_generated_batches(logged(&directory, &["-40", "27"]), 2);
    let runs = &state.model.simulation.retained.runs;
    assert_eq!(runs.len(), 2, "{}", state.model.simulation.execution.status);
    for run in runs {
        assert_eq!(run.lifecycle, SimulationRunLifecycle::Completed);
        assert_eq!(run.analyses.len(), 2);
    }
    assert_eq!(
        std::fs::read_to_string(directory.join("log.txt")).expect("the runs wrote log.txt"),
        "-40\n27\n"
    );
}

/// A relative HDL file path in a manual deck's run resolves beside the deck,
/// where `rspice run` of the same deck writes it, not in the application's
/// working directory: its `.op` and `.tran` each leave their line there.
#[test]
fn a_manual_decks_relative_file_is_written_beside_the_deck() {
    let directory = run_directory();
    std::fs::write(directory.join("logger.va"), LOGGER).expect("write the module");
    let source = "* a deck that writes beside itself\n.hdl \"logger.va\"\nv1 s 0 1\n\
                  xl s logger\n.op\n.tran 0.1n 1n\n.end\n";
    let deck = directory.join("deck.cir");
    std::fs::write(&deck, source).expect("write the deck");
    let run = run_manual_batch_at(source, &deck, SimulationRunLifecycle::Completed);
    assert_eq!(run.analyses.len(), 2);
    assert_eq!(
        std::fs::read_to_string(directory.join("log.txt")).expect("the run wrote log.txt"),
        "27\n27\n"
    );
}
