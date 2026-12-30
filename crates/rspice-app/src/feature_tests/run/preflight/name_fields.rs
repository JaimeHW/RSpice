//! The analyses' name fields and the names a test gives, through the whole
//! application: a field lists the nets inside an instance by their address,
//! a name the design lacks is marked where it is typed and refuses the run in
//! the field's words, and a rename on the schematic carries every name the
//! test gives, in one step of Undo.

use super::setup_page::{Control, Page};
use super::startup::{in_a_block, ran, rc, rc_in_a_block};
use super::*;
use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
use rspice_app_state::state::{
    Component, ComponentType, DesignNote, DesignNoteKind, NetLabel, Point, SavedOutput,
    SavedOutputCompatibility, SimulationPage,
};
use rspice_simulation_contract::design_names::DesignNameKind;
use rspice_simulation_contract::options::NodeVoltage;
use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};
use rspice_simulation_contract::stb_draft::{StbLoop, StbProbeReference};

/// `app` with a noise analysis selected, its output `output` and its input
/// the drive, VIN.
fn with_noise(mut app: RSpiceApp, output: &str) -> RSpiceApp {
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a default state owns a stable plan");
    let (id, _) = plan
        .insert(AnalysisKind::Noise)
        .expect("a noise analysis needs no other");
    let output = output.to_owned();
    plan.edit(id, |draft| {
        if let AnalysisDraft::Noise(setup) = draft {
            setup.output = output;
            setup.input = "VIN".to_owned();
        }
    })
    .expect("the noise analysis takes its names");
    app.state.simulate.active_analysis_instance = Some(id);
    app
}

/// The noise analysis's output and input source, as the plan holds them.
fn noise_names(app: &RSpiceApp) -> (String, String) {
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a stable plan");
    plan.instances()
        .iter()
        .find_map(|instance| match instance.draft() {
            AnalysisDraft::Noise(setup) => Some((setup.output.clone(), setup.input.clone())),
            _ => None,
        })
        .expect("the noise analysis")
}

/// An S-parameter port typed for the analysis names a net of the design, and
/// the run is refused where it does not: it once returned the network of an
/// open port. Where the design places RF ports, the analysis takes those, and
/// what is typed is not read.
#[test]
fn a_typed_port_on_a_net_the_design_lacks_refuses_the_run() {
    use rspice_app_state::state::{ComponentType, Point};
    let mut app = rc();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a default state owns a stable plan");
    let (id, _) = plan
        .insert(AnalysisKind::SParameter)
        .expect("an S-parameter analysis needs no other");
    plan.edit(id, |draft| {
        if let AnalysisDraft::SParameter(setup) = draft {
            setup.ports.truncate(1);
            setup.ports[0].node_pos = "rfin".to_owned();
        }
    })
    .expect("the analysis takes its port");
    let refusals = |app: &mut RSpiceApp| {
        app.invalidate_simulation_preflight();
        start(&mut app.state, &mut app.simulation_controller, false);
        app.settle_preflight();
        format!("{:?}", preflight_blockers(app))
    };
    let refused = refusals(&mut app);
    assert!(refused.contains("No net rfin in "), "{refused}");
    assert!(refused.contains("Node +"), "the field is named: {refused}");

    app.state
        .model
        .schematic
        .add_component(ComponentType::RfPort, Point::new(400, 400));
    let refused = refusals(&mut app);
    assert!(!refused.contains("rfin"), "{refused}");
}

/// The names the open list shows.
fn listed(page: &Page) -> Vec<&str> {
    page.controls
        .iter()
        .filter(|control| control.role == egui::accesskit::Role::ListBoxOption)
        .map(|control| control.label.as_str())
        .collect()
}

/// The noise form's Output well.
fn output_well(page: &Page) -> &Control {
    page.controls
        .iter()
        .find(|control| {
            control.label == "Output" && control.role == egui::accesskit::Role::TextInput
        })
        .expect("the noise form announces its Output field")
}

/// Typing an instance's address in the noise output lists the nets inside
/// it, in the address the engine knows them by, and the arrows and Enter
/// take one into the plan.
#[test]
fn the_noise_output_lists_the_nets_inside_an_instance_by_their_address() {
    let mut page = Page::open_on(with_noise(rc_in_a_block(), "out"), SimulationPage::Analyses);
    let at = output_well(&page).rect.center();
    page.click_at(at);
    page.type_over("x1.");
    page.pass(Vec::new());
    let shown = listed(&page);
    assert!(
        shown.contains(&"x1.out"),
        "the block's net is listed: {shown:?}"
    );
    assert!(
        shown.iter().all(|name| name.starts_with("x1.")),
        "only the block's nets: {shown:?}"
    );
    page.type_over("x1.ou");
    page.pass(Vec::new());
    assert_eq!(listed(&page), ["x1.out"]);
    page.key(egui::Key::ArrowDown);
    page.key(egui::Key::Enter);
    page.pass(Vec::new());
    assert_eq!(noise_names(&page.app).0, "x1.out");
}

/// Whether one of the page's labels states `words`.
fn says(page: &Page, words: &str) -> bool {
    page.texts.iter().any(|text| text.contains(words))
}

/// What the Output field holds while it is typed in stays the field's: the
/// plan, and the Netlist band that states it, keep the committed name until
/// the field lets go, here by Enter on a listed name.
#[test]
fn a_typed_name_reaches_the_netlist_when_the_field_lets_go() {
    let mut page = Page::open_on(with_noise(rc_in_a_block(), "out"), SimulationPage::Analyses);
    assert!(
        says(&page, ".noise V(out)"),
        "the committed output is stated"
    );
    let at = output_well(&page).rect.center();
    page.click_at(at);
    page.type_over("x1.ou");
    page.pass(Vec::new());
    assert!(
        says(&page, ".noise V(out)"),
        "the typed name is not stated yet"
    );
    assert!(!says(&page, "V(x1.ou)"));
    assert_eq!(noise_names(&page.app).0, "out", "nor held by the plan");
    page.key(egui::Key::ArrowDown);
    page.key(egui::Key::Enter);
    page.pass(Vec::new());
    assert_eq!(noise_names(&page.app).0, "x1.out");
    assert!(
        says(&page, ".noise V(x1.out)"),
        "Enter states the name taken"
    );
}

/// The devices the safe operating area limits name follow a rename, in the
/// spelling each limit wrote, and one Undo takes them back. A device the
/// design does not hold refuses the run by its name.
#[test]
fn a_limit_follows_its_device_and_one_the_design_lacks_refuses_the_run() {
    use rspice_simulation_contract::soa_draft::{SoaDialogState, SoaRuleDraft};

    let mut app = with_noise(rc_block_at_root(), "x1.out");
    let limit = |devices: &str| SoaRuleDraft {
        devices: devices.to_owned(),
        ..Default::default()
    };
    app.state.model.sim_setup.soa_checks = Some(SoaDialogState {
        devices: "VIN X1:R1".to_owned(),
        rules: vec![limit("x1.R1"), limit("")],
        ..Default::default()
    });
    let limits = |app: &RSpiceApp| {
        let checks = app.state.model.sim_setup.soa_checks.as_ref();
        let checks = checks.expect("the test has limits");
        (
            checks.devices.clone(),
            checks.rules[0].devices.clone(),
            checks.rules[1].devices.clone(),
        )
    };
    let before = limits(&app);
    let block = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "X1")
        .cloned()
        .expect("the root holds the block");
    assert!(
        app.state
            .model
            .rename_component_transaction(&block, "X2".to_owned())
            .expect("the block is renamed")
    );
    let renamed = ("VIN X2:R1".to_owned(), "x2.R1".to_owned(), String::new());
    assert_eq!(limits(&app), renamed);
    app.state
        .undo_project_design()
        .expect("the rename is undone");
    assert_eq!(limits(&app), before);

    app.state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a stable plan")
        .insert(AnalysisKind::Transient)
        .expect("a transient needs no other");
    let checks = app.state.model.sim_setup.soa_checks.as_mut();
    checks.expect("the test has limits").devices = "VIN X1:R7 M9".to_owned();
    app.invalidate_simulation_preflight();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    let blockers = format!("{:?}", preflight_blockers(&app));
    for name in ["X1.R7", "M9"] {
        assert!(
            blockers.contains(&format!("No part {name} in ")),
            "{blockers}"
        );
    }
    assert!(!blockers.contains("VIN"), "{blockers}");
}

/// A noise output the design does not hold is marked where it stands,
/// saying what is missing from where, kept as written, and the run is
/// refused by the field in the same words.
#[test]
fn a_noise_output_the_design_lacks_is_marked_and_refuses_the_run() {
    let page = Page::open_on(with_noise(rc(), "vref"), SimulationPage::Analyses);
    let reason = output_well(&page)
        .description
        .clone()
        .expect("the stale field says why");
    assert!(reason.starts_with("No net vref in "), "{reason}");
    let mut app = page.app;
    assert_eq!(noise_names(&app).0, "vref", "kept as written");
    app.invalidate_simulation_preflight();
    start(&mut app.state, &mut app.simulation_controller, false);
    app.settle_preflight();
    let blockers = format!("{:?}", preflight_blockers(&app));
    assert!(blockers.contains(&reason), "{blockers}");
    assert!(
        blockers.contains("Output"),
        "the field is named: {blockers}"
    );
}

/// `part` on the open drawing, each of its pins, in the order the netlist
/// writes them, on the net named for it.
fn tied(app: &mut RSpiceApp, mut part: Component, nets: &[&str]) {
    let document = app.state.model.schematic.document_mut_for_test();
    part.id = 1 + (document.components.iter().map(|part| part.id).max()).unwrap_or_default();
    let pins = part
        .terminal_positions()
        .into_iter()
        .map(|(_, at)| at)
        .collect::<Vec<_>>();
    assert_eq!(pins.len(), nets.len(), "{}: {pins:?}", part.name);
    for (pin, net) in pins.into_iter().zip(nets) {
        let id = 1 + (document.net_labels.iter().map(|label| label.id).max()).unwrap_or_default();
        document.net_labels.push(NetLabel::new(id, pin, *net));
    }
    document.components.push(part);
}

/// A test runs its own design, whichever drawing is open. With the inside of
/// a block on the canvas the test still sweeps a model only that block uses,
/// measures the loop at the top drawing's probe and the port placed there,
/// offers the probes of every instance by their address, and keeps the loop
/// chosen for a differential probe while its form is drawn.
#[test]
fn a_test_reads_its_own_design_while_the_inside_of_a_block_is_open() {
    let part = |kind, name: &str, value: &str, x: i32| {
        Component::new(0, kind, Point::new(x, 700)).with_name_value(name, value)
    };
    let mut app = rc();
    tied(
        &mut app,
        part(ComponentType::LoopProbe, "VLOOP1", "", 300),
        &["out", "far"],
    );
    tied(
        &mut app,
        part(ComponentType::DiffLoopProbe, "VDLOOP1", "", 500),
        &["far", "end", "cold", "0"],
    );
    tied(
        &mut app,
        part(ComponentType::Resistor, "RL", "1k", 600),
        &["end", "cold"],
    );
    let mut port = part(ComponentType::RfPort, "P1", "", 700);
    port.params = "port=1 z0=50".to_owned();
    tied(&mut app, port, &["end", "0"]);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .design_notes
        .push(
            DesignNote::new(
                1,
                Point::new(900, 900),
                DesignNoteKind::SpiceDirective,
                ".model DX D(IS=1e-14)",
            )
            .expect("a directive the netlist takes"),
        );
    app.state.sync_active_schematic_to_workspace();
    let mut app = in_a_block(app, &["R1", "C1"]);
    tied(
        &mut app,
        part(ComponentType::Diode, "D1", "DX", 100),
        &["out", "0"],
    );
    app.state.sync_active_schematic_to_workspace();
    let open = app.state.model.schematic.document();
    assert!(open.components.iter().any(|part| part.name == "D1"));
    assert!(!open.components.iter().any(|part| part.name == "VLOOP1"));

    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a stable plan");
    let [sweep, _, stability] = [
        AnalysisKind::DcSweep,
        AnalysisKind::SParameter,
        AnalysisKind::Stb,
    ]
    .map(|kind| plan.insert(kind).expect("the analysis needs no other").0);
    plan.edit(sweep, |draft| {
        if let AnalysisDraft::DcSweep(setup) = draft {
            setup.source = "DX:IS".to_owned();
            setup.start = "1e-14".to_owned();
            setup.stop = "3e-14".to_owned();
            setup.step = "1e-14".to_owned();
        }
    })
    .expect("the sweep takes the model");
    plan.edit(stability, |draft| {
        if let AnalysisDraft::Stb(setup) = draft {
            setup.probe_source = "VLOOP1".to_owned();
            setup.probe_reference = StbProbeReference::Placed;
        }
    })
    .expect("the stability analysis takes the probe");

    let names = app.state.model.design_names();
    assert_eq!(names.offered(DesignNameKind::Probe), ["VDLOOP1", "VLOOP1"]);
    ran(&mut app, "out");
    let run = &app.state.model.simulation.retained.runs[0];
    assert_eq!(run.analyses.len(), 4, "{:?}", run.analyses);

    let common_mode = |app: &mut RSpiceApp| {
        let plan = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan_mut()
            .expect("a stable plan");
        plan.edit(stability, |draft| {
            if let AnalysisDraft::Stb(setup) = draft {
                setup.probe_source = "VDLOOP1".to_owned();
                setup.pair = Some(StbLoop::CommonMode);
            }
        })
        .expect("the stability analysis takes the loop");
    };
    common_mode(&mut app);
    app.state.simulate.active_analysis_instance = Some(stability);
    tied(
        &mut app,
        part(ComponentType::LoopProbe, "VLOOP2", "", 300),
        &["in", "in"],
    );
    app.state.sync_active_schematic_to_workspace();
    let page = Page::open_on(app, SimulationPage::Analyses);
    assert_eq!(
        page.app
            .state
            .model
            .design_names()
            .offered(DesignNameKind::Probe),
        ["VDLOOP1", "VLOOP1", "x1.vloop2"]
    );
    let plan = page.app.state.model.sim_setup.stable_analysis_plan();
    let kept = plan
        .expect("a stable plan")
        .instances()
        .iter()
        .find_map(|instance| match instance.draft() {
            AnalysisDraft::Stb(setup) => Some(setup.pair),
            _ => None,
        });
    assert_eq!(kept, Some(Some(StbLoop::CommonMode)));
}

/// The RC with R1 and C1 made into a block, X1, while the root stays in
/// front: the block's own net is `x1.out`.
fn rc_block_at_root() -> RSpiceApp {
    use rspice_app_design::workbench::app::dialogs::hierarchy::create::{
        commit_create_hierarchy, open_create_hierarchy_dialog,
    };
    let mut app = rc();
    let block = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .filter(|component| component.name == "R1" || component.name == "C1")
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
    app.state.design.create_hierarchy.descend = false;
    commit_create_hierarchy(
        &mut app.state.design.create_hierarchy,
        &mut app.state.design.symbol,
        &mut app.state.model,
        &app.state.workbench,
    )
    .expect("the block is created");
    app
}

/// What the test's setup names that a rename can reach: the noise
/// analysis's output and input, the first initial condition's net and the
/// source the run set steps.
fn named(app: &RSpiceApp) -> (String, String, String, AxisTarget) {
    let (output, input) = noise_names(app);
    let setup = &app.state.model.sim_setup;
    (
        output,
        input,
        setup.options.initial_conditions[0].net.clone(),
        setup
            .run_set
            .dimensions
            .last()
            .expect("the axis")
            .target
            .clone(),
    )
}

/// Whether the plan's saved output probes the block `block`'s `out`, in the
/// deck's spelling or the design's address, which the outputs' own rename
/// writes.
fn saves_out_of(app: &RSpiceApp, block: &str) -> bool {
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a stable plan")
        .id();
    let saved = &app
        .state
        .model
        .workspace
        .content
        .plan_data(plan)
        .expect("the plan's data")
        .saved_outputs[0]
        .source_expression;
    saved.eq_ignore_ascii_case(&format!("V({block}.out)"))
        || saved.eq_ignore_ascii_case(&format!("V(/{block}/out)"))
}

/// Renaming the block and the drive on the schematic carries every name the
/// test gives that reaches them: the noise output and input, the initial
/// condition and the run set's source, each in the spelling it was written
/// in, and the saved output. One Undo takes each rename back with all of
/// them.
#[test]
fn a_rename_on_the_schematic_carries_the_tests_names_in_one_undo() {
    let mut app = with_noise(rc_block_at_root(), "x1.out");
    let mut options = app.state.model.sim_setup.options.clone();
    options.initial_conditions.push(NodeVoltage {
        net: "/X1/out".to_owned(),
        value: "250m".to_owned(),
    });
    app.state.model.sim_setup.commit_options(&options);
    let mut axis =
        RunSetDimension::new("dimension-drive", RunSetDimensionKind::Source, &["1", "2"]);
    axis.target = AxisTarget::Source {
        name: Some("VIN".to_owned()),
    };
    app.state.model.sim_setup.run_set.dimensions.push(axis);
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a stable plan")
        .id();
    app.state
        .model
        .workspace
        .content
        .add_saved_output(
            plan,
            SavedOutput::new(
                "block out",
                "V(x1.out)",
                SavedOutputCompatibility::AllCompatibleAnalyses,
            )
            .expect("a saved output"),
        )
        .expect("the plan saves it");
    let before = named(&app);
    let source = |name: &str| AxisTarget::Source {
        name: Some(name.to_owned()),
    };
    assert_eq!(
        before,
        (
            "x1.out".to_owned(),
            "VIN".to_owned(),
            "/X1/out".to_owned(),
            source("VIN"),
        )
    );
    assert!(saves_out_of(&app, "x1"));

    let component = |app: &RSpiceApp, name: &str| {
        app.state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("the root holds {name}"))
    };
    let block = component(&app, "X1");
    assert!(
        app.state
            .model
            .rename_component_transaction(&block, "X2".to_owned())
            .expect("the block is renamed")
    );
    let (output, input, start_net, target) = named(&app);
    assert_eq!(output, "x2.out", "the noise output follows the block");
    assert_eq!(input, "VIN");
    assert_eq!(start_net, "/X2/out", "the initial condition follows it");
    assert_eq!(target, source("VIN"));
    assert!(saves_out_of(&app, "x2"), "the saved output follows it");
    app.state
        .undo_project_design()
        .expect("the rename is undone");
    assert_eq!(named(&app), before, "one Undo takes every name back");
    assert!(saves_out_of(&app, "x1"), "the saved output goes back too");

    let drive = component(&app, "VIN");
    assert!(
        app.state
            .model
            .rename_component_transaction(&drive, "VS".to_owned())
            .expect("the drive is renamed")
    );
    let (output, input, _, target) = named(&app);
    assert_eq!(output, "x1.out");
    assert_eq!(input, "VS", "the noise input follows the drive");
    assert_eq!(target, source("VS"), "the run set's source follows it");
    app.state
        .undo_project_design()
        .expect("the rename is undone");
    assert_eq!(named(&app), before, "one Undo takes every name back");
    app.state
        .redo_project_design()
        .expect("the rename is redone");
    assert_eq!(noise_names(&app).1, "VS", "Redo carries the names again");
}

/// A part renamed inside a block is renamed in the expressions above that
/// read it, in the same step: Undo takes the name back there too, and Redo
/// gives it again.
#[test]
fn a_rename_inside_a_block_carries_the_expressions_that_read_it() {
    use rspice_app_state::state::{Component, ComponentType, Point};
    let mut app = rc_in_a_block();
    let root = app
        .state
        .model
        .workspace
        .content
        .simulation_root_reference()
        .key();
    let reader = Component::new(900, ComponentType::BehavioralSource, Point::new(900, 900))
        .with_name_value("B1", "V=I(X1.R1)*1k+V(X1.out)");
    app.state
        .model
        .workspace
        .content
        .schematic_buffers
        .get_mut(&root)
        .expect("the root is behind the block")
        .document_mut_for_test()
        .components
        .push(reader);
    let read = |app: &RSpiceApp| {
        let root = &app.state.model.workspace.content.schematic_buffers[&root];
        let parts = &root.document().components;
        let reader = parts.iter().find(|part| part.name == "B1");
        reader.expect("the root holds B1").value.clone()
    };
    let resistor = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "R1")
        .cloned()
        .expect("the block holds R1");
    app.state
        .model
        .rename_component_transaction(&resistor, "R7".to_owned())
        .expect("the resistor is renamed");
    assert_eq!(read(&app), "V=I(X1.R7)*1k+V(X1.out)");
    app.state
        .undo_project_design()
        .expect("the rename is undone");
    assert_eq!(read(&app), "V=I(X1.R1)*1k+V(X1.out)");
    app.state
        .redo_project_design()
        .expect("the rename is redone");
    assert_eq!(read(&app), "V=I(X1.R7)*1k+V(X1.out)");
}

/// A net renamed inside a block is renamed wherever it is read, in one step:
/// in the test's fields and its saved output, in the block's own expression
/// and directive, and in an expression above. The net of the same name on the
/// root sheet, a comment and a part keep theirs, and one Undo takes the new
/// name back everywhere.
#[test]
fn a_net_renamed_in_a_block_is_renamed_wherever_it_is_read() {
    let mut app = with_noise(rc_in_a_block(), "x1.out");
    let mut options = app.state.model.sim_setup.options.clone();
    for net in ["/X1/out", "out"] {
        options.initial_conditions.push(NodeVoltage {
            net: net.to_owned(),
            value: "250m".to_owned(),
        });
    }
    app.state.model.sim_setup.commit_options(&options);
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a stable plan")
        .id();
    let content = &mut app.state.model.workspace.content;
    let saved = SavedOutput::new(
        "ratio",
        "V(/X1/out)/V(out)",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    );
    content
        .add_saved_output(plan, saved.expect("a saved output"))
        .expect("the plan saves it");
    let reader = |id, name: &str, value: &str| {
        Component::new(id, ComponentType::BehavioralSource, Point::new(900, 900))
            .with_name_value(name, value)
    };
    let root = content.simulation_root_reference().key();
    let above = content.schematic_buffers.get_mut(&root).expect("the root");
    let above = above.document_mut_for_test();
    above
        .components
        .push(reader(900, "B1", "V=V(X1.out)+V(out)"));
    let block = app.state.model.schematic.document_mut_for_test();
    block
        .components
        .push(reader(901, "B2", "V=2*V(OUT)-I(out)"));
    let directive = DesignNote::new(
        902,
        Point::new(900, 700),
        DesignNoteKind::SpiceDirective,
        "* out starts low\n.ic V(out)=0\nR9 out 0 1meg",
    );
    block.design_notes.push(directive.expect("a directive"));
    app.state.sync_active_schematic_to_workspace();

    let names = |app: &RSpiceApp| {
        let content = &app.state.model.workspace.content;
        let value = |parts: &[Component], name: &str| {
            let part = parts.iter().find(|part| part.name == name);
            part.expect("the part").value.clone()
        };
        let block = app.state.model.schematic.document();
        let directive = block.design_notes.iter().find(|note| note.id == 902);
        [
            noise_names(app).0,
            (app.state.model.sim_setup.options.initial_conditions)
                .iter()
                .map(|row| row.net.clone())
                .collect::<Vec<_>>()
                .join(" "),
            content.plan_data(plan).expect("the plan").saved_outputs[0]
                .source_expression
                .clone(),
            value(
                &content.schematic_buffers[&root].document().components,
                "B1",
            ),
            value(&block.components, "B2"),
            directive.expect("the directive").text.clone(),
        ]
    };
    let before = names(&app);
    let label = (app.state.model.schematic.document().net_labels.iter())
        .find(|label| label.name.eq_ignore_ascii_case("out"))
        .cloned();
    let ports = app.state.model.schematic.document().components.iter();
    let port = ports
        .filter(|part| part.kind == ComponentType::Port)
        .find(|port| port.value.eq_ignore_ascii_case("out"))
        .cloned();
    match (label, port) {
        (Some(label), None) => {
            let renamed = app
                .state
                .model
                .edit_net_names("rename net label", &|schematic| {
                    schematic.rename_net_label(label.clone(), "vout".to_owned())
                });
            assert_eq!(renamed, Ok(true));
        }
        (label, port) => panic!("one label names the net: {label:?} {port:?}"),
    }
    assert_eq!(
        names(&app),
        [
            "x1.vout",
            "/X1/vout out",
            "V(/X1/vout)/V(out)",
            "V=V(X1.vout)+V(out)",
            "V=2*V(vout)-I(out)",
            "* out starts low\n.ic V(vout)=0\nR9 vout 0 1meg",
        ]
    );
    app.state
        .undo_project_design()
        .expect("the rename is undone");
    assert_eq!(names(&app), before, "one Undo takes every name back");
    app.state
        .redo_project_design()
        .expect("the rename is redone");
    assert_eq!(names(&app)[0], "x1.vout");
}

/// A part replaced by one of another kind has another name, which the form
/// says first. What reads the old part follows it, in the same step: a saved
/// output, a source's expression and a run set's axis; and the form lists
/// what the new part cannot answer. One Undo takes back the part and every
/// name.
#[test]
fn a_part_replaced_by_another_kind_takes_its_readers_along() {
    use rspice_app_design::workbench::app::dialogs::replace_instance::{
        ReplaceInstance, open_replace_instance_dialog,
    };
    use rspice_ui_kit::raster::HeadlessContext as _;
    let mut app = with_noise(rc(), "out");
    let mut axis = RunSetDimension::new(
        "dimension-part",
        RunSetDimensionKind::InstanceParameter,
        &["1k", "2k"],
    );
    axis.target = AxisTarget::InstanceParameter {
        part: Some(rspice_app_state::state::InstancePath::parse("/R1").expect("a path")),
        parameter: "value".to_owned(),
    };
    app.state.model.sim_setup.run_set.dimensions.push(axis);
    let plan = app.state.model.sim_setup.stable_analysis_plan();
    let plan = plan.expect("a stable plan").id();
    let saved = SavedOutput::new(
        "loss",
        "(V(in)-V(out))*I(R1)",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    );
    let content = &mut app.state.model.workspace.content;
    content
        .add_saved_output(plan, saved.expect("a saved output"))
        .expect("the plan saves it");
    let drawing = app.state.model.schematic.document_mut_for_test();
    drawing.components.push(
        Component::new(900, ComponentType::BehavioralSource, Point::new(900, 900))
            .with_name_value("B1", "V=1k*I(R1)"),
    );
    app.state.sync_active_schematic_to_workspace();
    let resistor = app.state.model.schematic.document().components.iter();
    let resistor = resistor
        .filter(|part| part.name == "R1")
        .map(|part| part.id);
    let resistor = resistor.last().expect("the resistor");
    let names = |app: &RSpiceApp| {
        let parts = &app.state.model.schematic.document().components;
        let part = |found: &dyn Fn(&Component) -> bool| parts.iter().find(|part| found(part));
        let content = &app.state.model.workspace.content;
        let axis = app.state.model.sim_setup.run_set.dimensions.last();
        [
            part(&|part| part.id == resistor)
                .expect("the part")
                .name
                .clone(),
            part(&|part| part.name == "B1").expect("B1").value.clone(),
            content.plan_data(plan).expect("the plan").saved_outputs[0]
                .source_expression
                .clone(),
            match &axis.expect("the axis").target {
                AxisTarget::InstanceParameter { part, .. } => {
                    part.as_ref().expect("a part").to_string()
                }
                other => panic!("{other:?}"),
            },
        ]
    };
    let before = names(&app);

    let selection = &mut app.state.model.schematic.session.editor.selection;
    selection.select_only_component(resistor);
    open_replace_instance_dialog(
        &mut app.state.design.replace_instance,
        &app.state.design.property_registry,
        &app.state.model,
        &mut app.state.workbench,
    );
    (app.state.design.replace_instance).choose_part("primitive/diode".to_owned());
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut said = Vec::new();
    let enter = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    for events in [Vec::new(), Vec::new(), vec![enter]] {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        let drawn = ctx.run_headless(input, |ui| {
            ReplaceInstance {
                dialog: &mut app.state.design.replace_instance,
                registry: &app.state.design.property_registry,
                model: &mut app.state.model,
                workbench: &mut app.state.workbench,
            }
            .render_replace_instance_dialog(ui.ctx());
        });
        let nodes = drawn
            .platform_output
            .accesskit_update
            .expect("a tree")
            .nodes;
        said.extend(nodes.iter().flat_map(|(_, node)| {
            [node.label(), node.value()]
                .into_iter()
                .flatten()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        }));
    }
    for row in ["D1", "Not in the new part"] {
        assert!(
            said.iter().any(|text| text.contains(row)),
            "{row}: {said:#?}"
        );
    }
    assert!(!app.state.design.replace_instance.open, "Enter replaces it");
    assert_eq!(
        names(&app),
        ["D1", "V=1k*I(D1)", "(V(in)-V(out))*I(D1)", "/D1"]
    );
    app.execute_command_key(
        rspice_app_workbench::workbench::framework::command_registry::ids::UNDO,
    );
    assert_eq!(
        names(&app),
        before,
        "one Undo takes the part and every name back"
    );
    assert!(
        app.state.model.project_undo_sequence().is_none() && !app.state.model.schematic.can_undo(),
        "the replacement is one step"
    );
}

/// A part and a directive are not parted from what they read by the edge of a
/// new cell, whichever side they are on: Create hierarchy says who reads
/// what. A comment reads nothing, and a net that becomes a pin has its name
/// on both sides.
#[test]
fn a_new_cell_does_not_part_a_reader_from_what_it_reads() {
    use rspice_app_design::workbench::app::dialogs::hierarchy::create::{
        commit_create_hierarchy, open_create_hierarchy_dialog,
    };
    let created = |inside: &[&str], capacitance: &str, source: &str, directive: &str| {
        let mut app = rc();
        let drawing = app.state.model.schematic.document_mut_for_test();
        let parts = drawing.components.iter_mut();
        for part in parts.filter(|part| part.name == "C1" && !capacitance.is_empty()) {
            part.value = capacitance.to_owned();
        }
        drawing.components.push(
            Component::new(900, ComponentType::BehavioralSource, Point::new(900, 900))
                .with_name_value("B1", source),
        );
        let note = DesignNote::new(
            901,
            Point::new(900, 700),
            DesignNoteKind::SpiceDirective,
            directive,
        );
        drawing.design_notes.push(note.expect("a directive"));
        let input = NetLabel::new(902, Point::new(150, 100), "in".to_owned());
        drawing.net_labels.push(input);
        app.state.sync_active_schematic_to_workspace();
        let parts = app.state.model.schematic.document().components.iter();
        let ids = parts.filter(|part| inside.contains(&part.name.as_str()));
        for id in ids.map(|part| part.id).collect::<Vec<_>>() {
            let editor = &mut app.state.model.schematic.session.editor;
            editor.selection.select_component(id);
        }
        open_create_hierarchy_dialog(&mut app.state.design.create_hierarchy, &mut app.state.model);
        commit_create_hierarchy(
            &mut app.state.design.create_hierarchy,
            &mut app.state.design.symbol,
            &mut app.state.model,
            &app.state.workbench,
        )
    };
    let refused = |made: Result<String, String>| made.expect_err("the cut parts them");
    let block: &[&str] = &["R1", "C1"];
    let note = "* V(out) is the output";
    assert_eq!(
        refused(created(block, "", "V=2*V(OUT)", note)),
        "B1 reads \u{201c}OUT\u{201d}, which would be inside the new cell. Select both or neither."
    );
    assert_eq!(
        refused(created(block, "", "V=1k*I(R1)", note)),
        "B1 reads \u{201c}R1\u{201d}, which would be inside the new cell. Select both or neither."
    );
    assert_eq!(
        refused(created(block, "", "V=1", &format!("{note}\n.ic V(out)=1"))),
        "The directive \u{201c}.ic V(out)=1\u{201d} reads \u{201c}out\u{201d}, which would be \
         inside the new cell. Change the directive, or select other parts."
    );
    assert_eq!(
        refused(created(&["C1"], "1n*(1+V(in))", "V=1", note)),
        "C1 reads \u{201c}in\u{201d}, which would not be in the new cell. Select both or neither."
    );
    created(block, "", "V=2*V(in)", note).expect("the input is a pin of the new cell");
}

/// A rename made with one test open carries the names the other tests give
/// as well: a second test's noise output follows the block. One Undo, made
/// with the second test open, takes the name back in both.
#[test]
fn a_rename_carries_the_names_every_test_gives() {
    let mut app = with_noise(rc_block_at_root(), "x1.out");
    let first = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a stable plan")
        .id();
    let second = app
        .state
        .model
        .sim_setup
        .duplicate_plan(first, "Second")
        .expect("the test copies")
        .cloned_plan_id;
    let open = |app: &mut RSpiceApp, plan| {
        app.state
            .model
            .sim_setup
            .activate_plan(plan)
            .expect("the test opens");
    };
    open(&mut app, first);
    let block = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "X1")
        .cloned()
        .expect("the root holds X1");

    assert!(
        app.state
            .model
            .rename_component_transaction(&block, "X2".to_owned())
            .expect("the block is renamed")
    );

    assert_eq!(
        noise_names(&app).0,
        "x2.out",
        "the open test's output follows"
    );
    open(&mut app, second);
    assert_eq!(
        noise_names(&app).0,
        "x2.out",
        "the other test's output follows"
    );
    app.state
        .undo_project_design()
        .expect("the rename is undone");
    assert_eq!(
        noise_names(&app).0,
        "x1.out",
        "Undo takes the open test's back"
    );
    open(&mut app, first);
    assert_eq!(noise_names(&app).0, "x1.out", "and the other test's");
}
