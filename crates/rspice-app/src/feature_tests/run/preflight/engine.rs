//! The engine pass: what it refuses, and where it is shown.

use super::*;

use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};

/// A model library whose five process sections each bin an NMOS family `nch`
/// and a PMOS family `pch` over a 6 x 6 grid of lengths and widths from
/// 0.15 µm and 0.2 µm. The section and family `short_gap` names bins nothing
/// below 0.25 µm.
pub(super) fn binned_library(short_gap: Option<(&str, &str)>) -> Vec<u8> {
    const LENGTHS: [f64; 7] = [0.15e-6, 0.25e-6, 0.5e-6, 1e-6, 2e-6, 5e-6, 20e-6];
    const WIDTHS: [f64; 7] = [0.2e-6, 0.5e-6, 1e-6, 2e-6, 5e-6, 10e-6, 100e-6];
    let mut text = String::new();
    for (process, shift) in [
        ("TT", 0.0),
        ("SS", 0.05),
        ("FF", -0.05),
        ("SF", 0.02),
        ("FS", -0.02),
    ] {
        text.push_str(&format!(".lib {process}\n"));
        for (polarity, name, threshold) in [("nmos", "nch", 0.42), ("pmos", "pch", -0.42)] {
            let threshold = threshold + shift;
            let shortest = usize::from(short_gap == Some((process, name)));
            let mut bin = 0;
            for length in LENGTHS[shortest..].windows(2) {
                for width in WIDTHS.windows(2) {
                    bin += 1;
                    text.push_str(&format!(
                        ".model {name}.{bin} {polarity} level=1 lmin={} lmax={} wmin={} \
                         wmax={} vto={threshold} kp=1e-4 lambda=0.02\n",
                        length[0], length[1], width[0], width[1]
                    ));
                }
            }
        }
        text.push_str(&format!(".endl {process}\n"));
    }
    text.into_bytes()
}

/// Step the run set's model-section row over `sections` of the model file
/// `file`, the row switched as it was.
pub(super) fn step_sections(state: &mut AppState, file: &str, sections: &[&str]) {
    let row = state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter_mut()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::ModelSection)
        .expect("the run set's model-section row");
    let mut stepped = RunSetDimension::new(&row.id, RunSetDimensionKind::ModelSection, sections);
    stepped.target = AxisTarget::ModelFile {
        file: Some(file.to_owned()),
    };
    stepped.name = file.to_owned();
    stepped.enabled = row.enabled;
    *row = stepped;
}

/// Leave enabled only the Run Set axes `kinds` names.
pub(super) fn enable_only(state: &mut AppState, kinds: &[RunSetDimensionKind]) {
    for dimension in &mut state.model.sim_setup.run_set.dimensions {
        dimension.enabled = kinds.contains(&dimension.kind());
    }
}

pub(super) fn add_operating_point(state: &mut AppState) {
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
    let plan = state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a default state owns a stable plan");
    let position = plan.instances().len();
    plan.insert_draft_with_id(
        rspice_app_state::product::AnalysisInstanceId::new(),
        AnalysisDraft::for_kind(AnalysisKind::OperatingPoint),
        true,
        position,
    )
    .expect("an operating point has no prerequisites");
}

/// The CMOS inverter example, its transistors bound to `nch` and `pch` of the
/// model file `binned.lib`, which every test reads, run over its sections SS,
/// TT and FF alone, with an operating point.
pub(super) fn inverter_on_binned_pdk(models: Vec<u8>) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    rspice_app_state::workbench::examples::load_example(
        "CMOS Inverter",
        &mut app.state.model.schematic,
    );
    add_operating_point(&mut app.state);
    // A file the project lists is read by every test.
    let file = app
        .state
        .model
        .model_library_manager
        .load_library_bytes("binned.lib", models, None)
        .expect("the binned model file reads");
    step_sections(&mut app.state, &file, &["SS", "TT", "FF"]);
    for component in &mut app.state.model.schematic.document_mut_for_test().components {
        match component.kind {
            rspice_app_state::state::ComponentType::Nmos => component.value = "nch".to_owned(),
            rspice_app_state::state::ComponentType::Pmos => component.value = "pch".to_owned(),
            _ => {}
        }
    }
    enable_only(&mut app.state, &[RunSetDimensionKind::ModelSection]);
    app
}

/// The inverter on a PDK whose FF section bins its NMOS nothing shorter than
/// 0.25 µm, run at SS, TT and FF: the 0.18 µm pull-down falls in no bin at FF
/// and in one at the other two. The engine refuses the FF point's deck alone,
/// and the finding is shown on the transistor as drawn.
#[test]
fn a_transistor_outside_its_bins_at_one_corner_is_refused_there_on_the_drawn_device() {
    let mut app = inverter_on_binned_pdk(binned_library(Some(("FF", "nch"))));
    let root = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    let pull_down = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "MN")
        .expect("the inverter draws MN")
        .id;

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let blockers = preflight_blockers(&app);
    let uncovered: Vec<&PreflightIssue> = blockers
        .iter()
        .filter(|issue| issue.check == "Model-bin coverage")
        .collect();
    assert_eq!(uncovered.len(), 1, "{blockers:#?}");
    let issue = uncovered[0].clone();
    assert!(
        issue.observed.contains("'MN'") && issue.observed.contains("L=0.18 µm"),
        "{issue:?}"
    );
    let refused_by = issue
        .observed
        .split("Refused by")
        .nth(1)
        .expect("the finding names what it refuses");
    assert!(
        refused_by.contains("FF") && !refused_by.contains("TT") && !refused_by.contains("SS"),
        "only the FF point is refused: {issue:?}"
    );
    assert_eq!(
        issue.remediation,
        PreflightRemediation::Drawing {
            cell_view: root.clone(),
            object: rspice_app_state::state::DrawnObject::Component {
                id: pull_down,
                name: "MN".to_owned(),
            },
        }
    );

    app.state.workbench.activate(Workspace::Verify);
    apply_remediation(&mut app, issue.remediation.clone());
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        root
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(pull_down),
        "following the finding selects MN"
    );
}

/// A Verilog-A cell `moded` whose discrete input `mode` is driven by a voltage
/// source, placed as `XS` in the configured root under a configuration that
/// executes Verilog-A views. The design's connect rules are a model library
/// bound to the plan: the shipped connect modules, and `rule_blocks`.
/// Returns the app, the root and the device's id.
pub(super) fn app_with_a_moded_device(
    rule_blocks: &str,
) -> (RSpiceApp, rspice_app_state::state::CellViewRef, u64) {
    moded_device_with(rule_blocks, "gnd", "")
}

/// The moded device with its analog pin `p` on `drv` as well, driven by a
/// 3.3 V/µs ramp over a 1 µs transient taken in 1 ns steps, the drive's
/// current `I(V1)` saved as `drive current`: that current over the ramp's voltage is the
/// device's conductance, 2 mS while `mode` reads low and 1 mS once the
/// converter drives it high.
pub(super) fn moded_device_on_a_ramp() -> RSpiceApp {
    use rspice_app_state::state::{ComponentType, SavedOutput, SavedOutputCompatibility};

    let (mut app, _, _) = moded_device_with("", "drv", "");
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.kind == ComponentType::VoltageSource)
        .expect("the drive")
        .value = "PWL(0 0 1u 3.3)".to_owned();
    app.state.sync_active_schematic_to_workspace();
    super::pipeline::edit_the_transient(&mut app.state, |draft| {
        draft.stop = "1u".to_owned();
        draft.step = "1n".to_owned();
        draft.max_step = "1n".to_owned();
    });
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the plan")
        .id();
    let drive = SavedOutput::new(
        "drive current",
        "I(V1)",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .expect("a current output");
    app.state
        .model
        .workspace
        .content
        .add_saved_output(plan, drive)
        .expect("the plan saves the drive's current");
    app
}

/// The moded device, its pin `p` on `p_net`, with `source_tail` written after
/// the module in its Verilog-A source.
pub(super) fn moded_device_with(
    rule_blocks: &str,
    p_net: &str,
    source_tail: &str,
) -> (RSpiceApp, rspice_app_state::state::CellViewRef, u64) {
    use rspice_app_state::state::{
        Cell, CellViewRef, ComponentType, Library, LibraryCellInstance, Point, ProjectSourceBundle,
        ProjectSourceOwner, View, ViewType,
    };

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    enable_only(&mut app.state, &[]);

    let mut rules = rspice_veriloga::connect::library::BUILTIN_CONNECT_MODULES
        .iter()
        .map(|(_, source)| *source)
        .collect::<String>();
    rules.push('\n');
    rules.push_str(rule_blocks);
    app.state
        .model
        .model_library_manager
        .load_library_bundle(
            "connections.lib",
            vec![
                (
                    "root.lib".to_owned(),
                    b".va \"rules.vams\" CONNECTIONS\n".to_vec(),
                ),
                ("rules.vams".to_owned(), rules.into_bytes()),
            ],
            None,
        )
        .expect("the connect rules import");

    // A cell whose Verilog-A view reads a discrete input.
    let device = CellViewRef::new("behavioral", "moded", "veriloga");
    app.state
        .model
        .library_manager
        .add_library(Library::new(&device.library));
    let mut view = View::new("veriloga", ViewType::VerilogA);
    view.metadata
        .insert("veriloga.module".to_owned(), "moded".to_owned());
    view.metadata.insert(
        "veriloga.ports".to_owned(),
        r#"[{"name":"p","direction":"inout","discipline":"electrical","carrier":"electrical"},{"name":"n","direction":"inout","discipline":"electrical","carrier":"electrical"},{"name":"mode","direction":"in","discipline":"logic","carrier":"logic"}]"#
            .to_owned(),
    );
    let mut cell = Cell::new(&device.cell);
    cell.add_view(view);
    app.state
        .model
        .library_manager
        .get_library_mut(&device.library)
        .expect("the device library")
        .add_cell(cell);
    let bundle = ProjectSourceBundle::try_new(
        ProjectSourceOwner::cell_view(device.clone()),
        "moded.va".to_owned(),
        format!(
            "`include \"disciplines.vams\"\nmodule moded(p, n, mode);\n  inout p, n;\n  input mode;\n  \
             electrical p, n;\n  logic mode;\n  analog I(p, n) <+ (mode ? 1m : 2m) * V(p, n);\nendmodule\n\
             {source_tail}"
        ),
        [],
        [],
    )
    .expect("a cell-view bundle");
    app.state
        .model
        .workspace
        .content
        .project_sources
        .insert_bundle(bundle)
        .expect("one bundle per cell view");

    // The testbench: `mode` on a driven net, the analog pins on ground.
    let top = CellViewRef::default_top();
    app.state.open_workspace_view(top.clone());
    let ports = rspice_design::library::metadata::metadata_ports(
        &app.state
            .model
            .library_manager
            .get_library(&device.library)
            .and_then(|library| library.get_cell(&device.cell))
            .and_then(|cell| cell.get_view(&device.view))
            .expect("the device view")
            .metadata,
    )
    .expect("the view states its ports");
    let schematic = &mut app.state.model.schematic;
    let origin = Point::new(300, 0);
    let mut instance = LibraryCellInstance::new(&device.library, &device.cell, &device.view);
    instance.bind_interface(&ports);
    let placed = schematic.add_library_cell_component(origin, instance);
    let component = schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == placed)
        .expect("the device is placed");
    component.name = "XS".to_owned();
    let terminals: Vec<Point> = component
        .terminal_positions()
        .into_iter()
        .map(|(_, at)| at)
        .collect();
    assert_eq!(terminals.len(), 3, "p, n and mode");
    for (at, net) in terminals.into_iter().zip([p_net, "gnd", "drv"]) {
        let outward = if (at.x - origin.x).abs() >= (at.y - origin.y).abs() {
            Point::new(at.x + (at.x - origin.x).signum() * 20, at.y)
        } else {
            Point::new(at.x, at.y + (at.y - origin.y).signum() * 20)
        };
        schematic
            .add_wire(vec![at, outward])
            .expect("the stub commits");
        schematic.add_net_label(outward, net.to_owned());
    }
    // + at (0, -10) onto `drv`, − at (0, 30) onto the ground at (0, 40).
    schematic.add_component(ComponentType::VoltageSource, Point::new(0, 10));
    schematic.add_component(ComponentType::Ground, Point::new(0, 40));
    schematic
        .add_wire(vec![Point::new(0, -10), Point::new(0, -30)])
        .expect("the drive commits");
    schematic.add_net_label(Point::new(0, -30), "drv".to_owned());
    schematic.add_component(ComponentType::Ground, Point::new(100, 70));
    schematic
        .add_wire(vec![Point::new(100, 60), Point::new(100, 40)])
        .expect("the return commits");
    schematic.add_net_label(Point::new(100, 40), "gnd".to_owned());
    app.state.sync_active_schematic_to_workspace();
    // The configuration that executes Verilog-A views, as the library shelf
    // places a device under one.
    app.state
        .model
        .workspace
        .content
        .configuration_sets
        .create(rspice_app_state::state::ConfigurationSetDefinition {
            name: "Behavioral".to_owned(),
            root: top.clone(),
            dut_path: "/XS".to_owned(),
            executable_view_policy: vec!["veriloga".to_owned()],
            stop_views: vec!["veriloga".to_owned()],
            unresolved_policy: rspice_app_state::state::UnresolvedBindingPolicy::BlockNetlist,
            black_box_policy:
                rspice_app_state::state::ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
            overrides: Vec::new(),
            cell_bindings: Vec::new(),
            model_profile: rspice_app_state::state::ConfigurationModelProfile::ProjectRunSetSections,
            owner: "Behavioral design".to_owned(),
        })
        .expect("the executable configuration");
    (app, top, placed)
}

/// A Verilog-A device whose discrete input `mode` is driven by a voltage
/// source, in a design whose one connect-rule block bridges only the other
/// way. The crossing is the builder's to bridge, and it cannot: the finding is
/// its refusal, shown on the device whose port the crossing is, and it names
/// the setting that chooses the block.
#[test]
fn a_crossing_the_connect_rules_cannot_bridge_is_shown_on_the_device() {
    let (mut app, top, placed) =
        app_with_a_moded_device("connectrules only_d2a; connect d2a; endconnectrules\n");

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let blockers = preflight_blockers(&app);
    let crossing = blockers
        .iter()
        .find(|issue| issue.check == "Connect rules")
        .unwrap_or_else(|| panic!("the builder refuses the crossing: {blockers:#?}"));
    assert!(
        crossing.observed.contains("connect rules do not settle it"),
        "{crossing:?}"
    );
    assert!(
        crossing.required.as_ref().is_some_and(|required| {
            required.contains("Rule set") && required.contains("Connect rules page")
        }),
        "{crossing:?}"
    );
    let remediation = crossing.remediation.clone();
    let PreflightRemediation::Drawing { cell_view, object } = &remediation else {
        panic!("the finding is located on the drawing: {crossing:?}");
    };
    assert_eq!(cell_view, &top);
    let rspice_app_state::state::DrawnObject::Component { id, .. } = object else {
        panic!("the finding names the device: {crossing:?}");
    };
    assert_eq!(*id, placed);

    app.state.workbench.activate(Workspace::Verify);
    apply_remediation(&mut app, remediation);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        top
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(placed),
        "following the finding selects the device"
    );
}

/// Two blocks that each convert the crossing, at different supplies.
pub(super) const TWO_RULE_BLOCKS: &str = "connectrules Low; connect a2d #(.vsup(1.0)); endconnectrules\n\
                               connectrules High; connect a2d #(.vsup(5.0)); endconnectrules\n";

/// A design whose libraries declare two connect-rule blocks has no block until
/// the run names one, so every crossing is refused. Nothing drawn owns that
/// choice: the finding opens the Connect rules page, where the block is
/// named.
#[test]
fn two_connect_rule_blocks_are_refused_until_the_plan_names_one() {
    let (mut app, _, _) = app_with_a_moded_device(TWO_RULE_BLOCKS);

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let blockers = preflight_blockers(&app);
    let unnamed = blockers
        .iter()
        .find(|issue| issue.check == "Connect rules")
        .unwrap_or_else(|| panic!("two blocks and no choice is refused: {blockers:#?}"))
        .clone();
    assert!(
        unnamed
            .observed
            .contains("Multiple connectrules configurations")
            && unnamed.observed.contains("'Low'")
            && unnamed.observed.contains("'High'"),
        "{unnamed:?}"
    );
    assert!(
        unnamed
            .required
            .as_ref()
            .is_some_and(|required| required.contains("Rule set")),
        "{unnamed:?}"
    );
    assert_eq!(unnamed.remediation, PreflightRemediation::ConnectRules);

    apply_remediation(&mut app, unnamed.remediation.clone());
    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(
        app.state.simulate.simulation_page,
        rspice_app_state::state::SimulationPage::ConnectRules,
        "the finding opens the page where the block is named"
    );
}

/// Naming one of the two blocks where the run's connect rules are selected
/// puts it on the deck's options card, and the same design is then
/// authorized.
#[test]
fn a_connect_rule_block_named_in_the_plan_reaches_the_deck_and_clears_the_refusal() {
    let (mut app, _, _) = app_with_a_moded_device(TWO_RULE_BLOCKS);
    let unnamed_deck =
        rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
            &app.state.model,
        )
        .expect("the design netlists");
    assert!(!unnamed_deck.contains("CONNECTRULES"), "{unnamed_deck}");

    let options = rspice_simulation_contract::options::SimulationOptions {
        connect_rules: Some("High".to_owned()),
        ..app.state.model.sim_setup.options.clone()
    };
    app.state.model.sim_setup.commit_options(&options);
    app.state
        .model
        .sim_setup
        .commit_active_plan_configuration_change("Updated simulation solver options.")
        .expect("the plan takes the block");
    let deck = rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
        &app.state.model,
    )
    .expect("the design netlists");
    assert!(deck.contains("+ CONNECTRULES=\"High\""), "{deck}");

    app.invalidate_simulation_preflight();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let report = app
        .state
        .runs
        .preflight
        .report
        .as_ref()
        .expect("the pass retains its report");
    assert!(report.blockers.is_empty(), "{:#?}", report.blockers);
    assert!(
        report.prepared.is_some(),
        "the run with a named block is authorized"
    );
}

/// The pass keeps the converters the engine inserts beside its report, each
/// as the row `rspice check --converters` prints for the deck and with the
/// drawn net it converts, which selecting the row opens. Whatever drops the
/// report drops them.
#[test]
fn a_checked_run_lists_the_converters_its_decks_insert_on_their_drawn_nets() {
    let (mut app, top, _) = app_with_a_moded_device(TWO_RULE_BLOCKS);
    let options = rspice_simulation_contract::options::SimulationOptions {
        connect_rules: Some("High".to_owned()),
        ..app.state.model.sim_setup.options.clone()
    };
    app.state.model.sim_setup.commit_options(&options);
    app.state
        .model
        .sim_setup
        .commit_active_plan_configuration_change("Updated simulation solver options.")
        .expect("the plan takes the block");
    app.invalidate_simulation_preflight();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let sets = &app.state.runs.preflight.converters;
    assert_eq!(sets.len(), 1, "{sets:#?}");
    let [converter] = sets[0].converters.as_slice() else {
        panic!("one boundary, one converter: {sets:#?}");
    };
    let [net, port, converts, module, rule, supply, set] = &converter.cells;
    assert!(net.eq_ignore_ascii_case("drv"), "{converter:#?}");
    assert!(
        !converter
            .cells
            .iter()
            .any(|cell| cell.contains("__rspice_auto")),
        "the row names the module and port, not the engine's instance: {converter:#?}"
    );
    assert!(
        port.to_ascii_lowercase().ends_with(".mode"),
        "{converter:#?}"
    );
    assert_eq!(
        [converts, module, rule, supply, set].map(String::as_str),
        ["A\u{2192}D", "a2d", "High", "5 V", "-"],
        "{converter:#?}"
    );
    let PreflightRemediation::Drawing {
        cell_view,
        object: rspice_app_state::state::DrawnObject::Net { name, .. },
    } = &converter.net
    else {
        panic!("the row opens the drawn net: {converter:#?}");
    };
    assert_eq!((cell_view, name.as_str()), (&top, "drv"));

    app.invalidate_simulation_preflight();
    assert!(app.state.runs.preflight.converters.is_empty());
}

/// A cell `amp` behind one `VSS` port, drawn by `draw` with its return at
/// (0, 30), placed once as `XAMP` in the configured root with `VSS` on
/// ground. The root is left open, with an operating point in its plan.
pub(super) fn app_with_an_amp_instance(
    draw: impl FnOnce(&mut rspice_app_state::state::SchematicState),
) -> (RSpiceApp, rspice_app_state::state::CellViewRef) {
    use rspice_app_state::state::{
        Cell, CellViewRef, ComponentType, LibraryCellInstance, PendingPortPlacement, Point,
        PortDirectionType, PortDiscipline, View, ViewType,
    };

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    enable_only(&mut app.state, &[]);
    add_operating_point(&mut app.state);
    let root = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference();
    let amp = CellViewRef::new(&root.library, "amp", "schematic");
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    app.state
        .model
        .library_manager
        .edit_library(&root.library)
        .expect("the root's library is the project's")
        .add_cell(cell);

    app.state.open_workspace_view(amp.clone());
    let schematic = &mut app.state.model.schematic;
    let pending = PendingPortPlacement::new(
        "VSS",
        PortDirectionType::InOutPower,
        PortDiscipline::Electrical,
        schematic.topology_version(),
        schematic.next_interface_order(),
    );
    let port = schematic
        .place_pending_port(Point::new(0, 100), pending)
        .expect("VSS places");
    let vss = terminal(schematic, port, 0);
    draw(schematic);
    let mut run = vec![Point::new(0, 30), Point::new(0, vss.y)];
    if vss.x != 0 {
        run.push(vss);
    }
    schematic.add_wire(run).expect("the return reaches VSS");
    app.state.sync_active_schematic_to_workspace();
    let ports = app
        .state
        .model
        .workspace
        .content
        .schematic_buffers
        .get(&amp.key())
        .expect("amp is saved to the workspace")
        .document()
        .interface_ports();

    app.state.open_workspace_view(root);
    let schematic = &mut app.state.model.schematic;
    let mut binding = LibraryCellInstance::new(&amp.library, &amp.cell, &amp.view);
    binding.bind_interface(&ports);
    let instance = schematic.add_library_cell_component(Point::new(300, 0), binding);
    schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == instance)
        .expect("XAMP is placed")
        .name = "XAMP".to_owned();
    let pin = terminal(schematic, instance, 0);
    let foot = Point::new(pin.x, pin.y + 40);
    schematic
        .add_wire(vec![pin, foot])
        .expect("VSS's stub commits");
    schematic.add_component(ComponentType::Ground, Point::new(foot.x, foot.y + 10));
    app.state.sync_active_schematic_to_workspace();
    (app, amp)
}

/// Where a placed component's `index`th terminal is.
fn terminal(
    schematic: &rspice_app_state::state::SchematicState,
    component: u64,
    index: usize,
) -> rspice_app_state::state::Point {
    schematic
        .document()
        .components
        .iter()
        .find(|candidate| candidate.id == component)
        .expect("the component is placed")
        .terminal_positions()[index]
        .1
}

/// A forced node inside a placed cell is refused on the net as `amp` draws
/// it, and following the finding opens `amp` with the net's wire selected —
/// not the root, which draws no such net.
#[test]
fn a_forced_node_inside_an_instance_is_shown_in_the_cell_that_draws_it() {
    use rspice_app_state::state::{ComponentType, Point};

    let (mut app, amp) = app_with_an_amp_instance(|schematic| {
        // + at (0, -10) onto `isl`, − at (0, 30) onto the return.
        schematic.add_component(ComponentType::CurrentSource, Point::new(0, 10));
        schematic.add_component(ComponentType::Capacitor, Point::new(60, -10));
        for (from, to) in [
            (Point::new(0, -10), Point::new(40, -10)),
            (Point::new(80, -10), Point::new(80, 30)),
            (Point::new(80, 30), Point::new(0, 30)),
        ] {
            schematic
                .add_wire(vec![from, to])
                .expect("the wire commits");
        }
        schematic.add_net_label(Point::new(0, -10), "isl".to_owned());
    });

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let blockers = preflight_blockers(&app);
    let island = blockers
        .iter()
        .find(|issue| issue.check == "Nodes without a DC path")
        .unwrap_or_else(|| panic!("the operating point refuses isl: {blockers:#?}"));
    assert!(island.observed.contains("'isl' in /XAMP"), "{island:?}");
    let remediation = island.remediation.clone();
    let PreflightRemediation::Drawing { cell_view, object } = &remediation else {
        panic!("the finding is located on the drawing: {island:?}");
    };
    assert_eq!(cell_view, &amp, "shown in the cell that draws it");
    let rspice_app_state::state::DrawnObject::Net { name, wire, .. } = object else {
        panic!("the finding names a net: {island:?}");
    };
    assert_eq!(name, "isl");
    let wire = wire.expect("isl is drawn on a wire");

    app.state.workbench.activate(Workspace::Verify);
    apply_remediation(&mut app, remediation);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        amp
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_wire(wire),
        "following the finding selects the wire that draws isl in amp"
    );
}

/// `amp` drives a source straight across a winding, and the root places it
/// as `XAMP`. Returns the winding's id in `amp` with the application.
fn app_with_a_winding_loop_in_amp() -> (RSpiceApp, rspice_app_state::state::CellViewRef, u64) {
    use rspice_app_state::state::{ComponentType, Point};

    let mut winding = 0;
    let (app, amp) = app_with_an_amp_instance(|schematic| {
        schematic.add_component(ComponentType::VoltageSource, Point::new(0, 10));
        winding = schematic.add_component(ComponentType::Inductor, Point::new(60, -10));
        for (from, to) in [
            (Point::new(0, -10), Point::new(40, -10)),
            (Point::new(80, -10), Point::new(80, 30)),
            (Point::new(80, 30), Point::new(0, 30)),
        ] {
            schematic
                .add_wire(vec![from, to])
                .expect("the wire commits");
        }
    });
    (app, amp, winding)
}

/// A source across a winding inside a placed cell runs under the best
/// available reading, which gives the winding a picoohm at DC as QSPICE does.
/// The run's warning names the winding under `XAMP` and is shown on the
/// winding `amp` draws, and following it opens `amp` with the winding
/// selected.
#[test]
fn a_winding_loop_inside_an_instance_is_warned_of_in_the_cell_that_draws_it() {
    let (mut app, amp, winding) = app_with_a_winding_loop_in_amp();

    app.queued_by_its_check();
    let blockers = preflight_blockers(&app);
    assert!(blockers.is_empty(), "{blockers:?}");
    assert!(app.dispatch_frame().is_empty());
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

    let warning = winding_loop_warning(&app);
    let name = app
        .state
        .model
        .workspace
        .content
        .schematic_buffers
        .get(&amp.key())
        .expect("amp is saved to the workspace")
        .document()
        .components
        .iter()
        .find(|component| component.id == winding)
        .map(|component| component.name.clone())
        .expect("amp draws the winding");
    assert!(
        warning
            .subject
            .object
            .eq_ignore_ascii_case(&format!("XAMP.{name}"))
            && warning.message.contains(&warning.subject.object),
        "the warning names {name} under XAMP: {warning:#?}"
    );
    assert_eq!(
        warning.subject.cell_view.as_ref(),
        Some(&amp),
        "shown in the cell that draws it"
    );
    assert!(
        routes_to_component(warning.route.as_ref(), &amp, winding),
        "the warning is shown on the winding: {warning:#?}"
    );
    let route = warning.route.clone().expect("the warning has a route");

    app.state.workbench.activate(Workspace::Verify);
    app.state.model.diagnostics.request_route(route);
    crate::workbench::diagnostic_routes::apply_pending(&egui::Context::default(), &mut app);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        amp
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(winding),
        "following the warning selects the winding in amp"
    );
}

/// Read as Xyce reads it, a source across a winding inside a placed cell is
/// refused on the winding `amp` draws, and following the finding opens `amp`
/// with it selected.
#[test]
fn under_xyce_a_winding_loop_inside_an_instance_is_refused_in_the_cell_that_draws_it() {
    let (mut app, amp, winding) = app_with_a_winding_loop_in_amp();
    app.state.model.sim_setup.options.compatibility =
        rspice_app_simulate::simulation::dialog::SimulationCompatibility::Xyce;

    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();

    let blockers = preflight_blockers(&app);
    let closed = blockers
        .iter()
        .find(|issue| issue.check == "Voltage-source loops")
        .unwrap_or_else(|| panic!("the operating point refuses the loop: {blockers:#?}"));
    let remediation = closed.remediation.clone();
    let PreflightRemediation::Drawing { cell_view, object } = &remediation else {
        panic!("the finding is located on the drawing: {closed:?}");
    };
    assert_eq!(cell_view, &amp, "shown in the cell that draws it");
    let rspice_app_state::state::DrawnObject::Component { id, .. } = object else {
        panic!("the finding names the winding: {closed:?}");
    };
    assert_eq!(*id, winding);
    assert!(closed.observed.contains("in /XAMP"), "{closed:?}");

    app.state.workbench.activate(Workspace::Verify);
    apply_remediation(&mut app, remediation);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        amp
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(winding),
        "following the finding selects the winding in amp"
    );
}
