//! The result inspector's cross-probe into Design, and its route to the
//! run's details, observed through a whole application.

use crate::workbench::RSpiceApp;
use egui::Pos2;
use egui::Rect;
use egui::Vec2;
use rspice_app_results::workbench::docks::inspector::results::*;
use rspice_app_results::workbench::docks::inspector::run_details;
use rspice_app_results::workbench::documents::result_document::ResultViewer;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::ui::tokens::Tokens;
use rspice_app_workbench::workbench::docks::inspector::show;
use rspice_results_ui::session::PaneAxis;
use rspice_ui_kit::raster::HeadlessContext as _;

#[test]
fn historical_result_revision_cannot_cross_probe_current_geometry() {
    let mut app = result_app_with_current_out_map(false);
    let stale_revision = app
        .state
        .model
        .workspace
        .content
        .project
        .revision()
        .next()
        .expect("next project revision");
    let run = app
        .state
        .model
        .simulation
        .active_run()
        .expect("prepared retained run");
    let analysis_id = run.analyses[0]
        .provenance()
        .expect("prepared analysis provenance")
        .source_instance_id();
    let receipt = rspice_app_state::state::PreparedRunReceipt::new(
        rspice_app_state::state::PreparedRunReceiptInput {
            source_domain: rspice_app_state::state::AnalysisResultSourceDomain::SimulationPlan,
            simulation_plan_id: Some(rspice_app_state::product::SimulationPlanId::new()),
            project_revision: stale_revision,
            prepared_snapshot_digest: rspice_app_state::product::ContentDigest::from_bytes(
                [0x51; 32],
            ),
            source_content_digest: rspice_app_state::product::ContentDigest::from_bytes([0x52; 32]),
            source_check_receipt: rspice_app_state::state::PreparedSourceCheckReceipt::SchematicDrc(
                rspice_app_state::product::ContentDigest::from_bytes([0x53; 32]),
            ),
            project_model_sources: Vec::new(),
            specifications: Vec::new(),
            specification_policy:
                rspice_results::specification::PreparedSpecificationPolicy::default(),
            tasks: vec![
                rspice_app_state::state::PreparedRunTaskReceipt::new(
                    analysis_id,
                    stale_revision,
                    Vec::new(),
                    1,
                    rspice_app_state::product::ContentDigest::from_bytes([0x54; 32]),
                )
                .expect("valid prepared task"),
            ],
        },
    )
    .expect("valid stale receipt");
    let mut stale_run = rspice_app_state::state::SimulationRun::new_prepared(1, receipt);
    stale_run.add_analysis(
        rspice_app_state::state::AnalysisResult::new(
            1,
            rspice_app_state::state::AnalysisType::Transient,
            "historical TRAN",
        )
        .with_provenance(
            rspice_app_state::state::AnalysisResultProvenance::new_with_source_domain(
                rspice_app_state::state::AnalysisResultSourceDomain::SimulationPlan,
                analysis_id,
                stale_revision,
                rspice_app_state::product::ContentDigest::from_bytes([0x54; 32]),
                Vec::new(),
            )
            .expect("valid historical analysis provenance"),
        )
        .with_waveforms(vec![rspice_app_state::state::RetainedTrace::new(
            "V(out)",
            vec![0.0, 1.0],
            vec![0.0, 1.0],
            "#ffbd2e",
        )]),
    );
    app.state.model.simulation.retained.runs[0] = stale_run;
    app.state.model.simulation.place_shown_run(Some(0));
    app.state.results.results.session.selected_trace = Some(
        rspice_results_ui::selection::SelectedResultTrace::from_run_indices(
            &app.state.model.simulation.retained.runs[0],
            0,
            0,
        )
        .expect("selected historical trace"),
    );

    let error = cross_probe(&mut app, "V(out)").expect_err("historical result must fail closed");

    assert!(error.contains("changed since this run"), "{error}");
    assert_eq!(app.state.workbench.workspace, Workspace::Results);
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .wires
            .is_empty()
    );
}

/// The Results inspector names the run and leaves its provenance to Run
/// details…, which holds the identifiers and the executed deck the panel no
/// longer shows.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn run_provenance_lives_in_run_details_not_on_the_panel() {
    let mut app = waves_details_app();
    let (_, nodes) = run_inspector(&mut app, INSPECTOR_DEFAULT_WIDTH, 2400.0);
    let labelled = |nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)], label: &str| {
        nodes.iter().any(|(_, node)| node.label() == Some(label))
    };
    assert!(
        labelled(&nodes, "Run details\u{2026}"),
        "no route to the run's details"
    );
    for gone in [
        "Dataset ID",
        "Run sequence",
        "Execution target",
        "Samples",
        "Visibility",
    ] {
        assert!(!labelled(&nodes, gone), "{gone} is still on the panel");
    }

    let run_id = app
        .state
        .model
        .simulation
        .active_run()
        .expect("retained run")
        .id;
    run_details::open(
        &mut app.state.results.run_details,
        &app.state.model.simulation,
        run_id,
    );
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let frame = |app: &mut RSpiceApp| {
        let mut nodes = Vec::new();
        for _ in 0..2 {
            let output = ctx.run_headless(egui::RawInput::default(), |ui| {
                run_details::show(
                    ui.ctx(),
                    &mut app.state.results.run_details,
                    &app.state.model,
                );
            });
            nodes = output
                .platform_output
                .accesskit_update
                .map(|update| update.nodes)
                .unwrap_or_default();
        }
        nodes
    };
    // The identifiers close the dialog, folded until the reader asks.
    let nodes = frame(&mut app);
    assert!(labelled(&nodes, "Run"), "Run details lacks the run's name");
    for folded in ["Dataset ID", "Dataset digest", "Run ID"] {
        assert!(!labelled(&nodes, folded), "{folded} is not folded away");
    }
    app.state
        .results
        .run_details
        .as_mut()
        .expect("Run details is open")
        .show_identifiers();
    let nodes = frame(&mut app);
    for present in ["Dataset ID", "Dataset digest", "Run ID"] {
        assert!(labelled(&nodes, present), "Run details lacks {present}");
    }

    run_details::open(
        &mut app.state.results.run_details,
        &app.state.model.simulation,
        u64::MAX,
    );
    assert_eq!(
        app.state
            .results
            .run_details
            .as_ref()
            .map(|details| details.run_id),
        Some(run_id),
        "a run no longer retained opens nothing"
    );
}

/// A Results app over a run whose `V(out)` maps onto the drawing's OUT net;
/// with `plot_under_design`, the reader left Design with its dock on the
/// plot.
pub(crate) fn result_app_with_current_out_map(plot_under_design: bool) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    if plot_under_design {
        app.state.workbench.activate(Workspace::Design);
        app.state.workbench.show_plot_page();
    }
    app.state.workbench.activate(Workspace::Results);
    let project_revision = app.state.model.workspace.content.project.revision();
    let analysis_id = rspice_app_state::product::AnalysisInstanceId::new();
    let receipt = rspice_app_state::state::PreparedRunReceipt::new(
        rspice_app_state::state::PreparedRunReceiptInput {
            source_domain: rspice_app_state::state::AnalysisResultSourceDomain::SimulationPlan,
            simulation_plan_id: Some(rspice_app_state::product::SimulationPlanId::new()),
            project_revision,
            prepared_snapshot_digest: rspice_app_state::product::ContentDigest::from_bytes(
                [0x11; 32],
            ),
            source_content_digest: rspice_app_state::product::ContentDigest::from_bytes([0x22; 32]),
            source_check_receipt: rspice_app_state::state::PreparedSourceCheckReceipt::SchematicDrc(
                rspice_app_state::product::ContentDigest::from_bytes([0x33; 32]),
            ),
            project_model_sources: Vec::new(),
            specifications: Vec::new(),
            specification_policy:
                rspice_results::specification::PreparedSpecificationPolicy::default(),
            tasks: vec![
                rspice_app_state::state::PreparedRunTaskReceipt::new(
                    analysis_id,
                    project_revision,
                    Vec::new(),
                    1,
                    rspice_app_state::product::ContentDigest::from_bytes([0x44; 32]),
                )
                .expect("valid prepared task"),
            ],
        },
    )
    .expect("valid prepared run receipt");
    app.state
        .model
        .simulation
        .start_prepared_run(receipt)
        .unwrap()
        .add_analysis(
            rspice_app_state::state::AnalysisResult::new(
                1,
                rspice_app_state::state::AnalysisType::Transient,
                "retained TRAN",
            )
            .with_provenance(
                rspice_app_state::state::AnalysisResultProvenance::new_with_source_domain(
                    rspice_app_state::state::AnalysisResultSourceDomain::SimulationPlan,
                    analysis_id,
                    project_revision,
                    rspice_app_state::product::ContentDigest::from_bytes([0x44; 32]),
                    Vec::new(),
                )
                .expect("valid prepared analysis provenance"),
            )
            .with_waveforms(vec![rspice_app_state::state::RetainedTrace::new(
                "V(out)",
                vec![0.0, 1.0],
                vec![0.0, 1.0],
                "#ffbd2e",
            )]),
        );
    app.state.results.results.session.selected_trace = Some(
        rspice_results_ui::selection::SelectedResultTrace::from_run_indices(
            app.state
                .model
                .simulation
                .active_run()
                .expect("retained run"),
            0,
            0,
        )
        .expect("selected retained trace"),
    );
    let a = rspice_app_state::state::Point::new(0, 0);
    let b = rspice_app_state::state::Point::new(40, 0);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(rspice_app_state::state::Wire::new(91, vec![a, b]));
    app.state.model.simulation.source.cross_probe.update(
        app.state.model.workspace.content.active_view.clone(),
        std::collections::HashMap::from([(a, "OUT".to_owned()), (b, "OUT".to_owned())]),
        std::collections::HashMap::from([("OUT".to_owned(), vec![a, b])]),
        std::collections::HashMap::new(),
        app.state.model.schematic.topology_version(),
    );
    app
}

/// The fixture's map as a run of `root` reads it, with `block` emitted as a
/// master of its own: the OUT conductor drawn on the block's sheet, and on
/// the root's at the same place.
fn install_block_map(
    app: &mut RSpiceApp,
    root: rspice_app_state::state::CellViewRef,
    block: rspice_app_state::state::CellViewRef,
) {
    use rspice_simulation::netlist_gen::{MasterCrossProbe, SheetNetGeometry};
    let a = rspice_app_state::state::Point::new(0, 0);
    let b = rspice_app_state::state::Point::new(40, 0);
    let out = || {
        std::collections::HashMap::from([(
            None,
            SheetNetGeometry {
                point_to_net: std::collections::HashMap::from([
                    (a, "OUT".to_owned()),
                    (b, "OUT".to_owned()),
                ]),
                net_to_points: std::collections::HashMap::from([("OUT".to_owned(), vec![a, b])]),
                net_segments: std::collections::HashMap::new(),
            },
        )])
    };
    let topology = app.state.model.schematic.topology_version();
    app.state.model.simulation.source.cross_probe.install(
        root,
        out(),
        topology,
        vec![MasterCrossProbe {
            reference: block,
            sheets: out(),
            topology_version: topology,
        }],
    );
}

/// Cross-probe `signal` as the inspector's button does, then answer what the
/// gesture raised, as the shell does once the inspector returns: Design
/// opens there.
pub(crate) fn cross_probe(app: &mut RSpiceApp, signal: &str) -> Result<(), String> {
    let outcome = cross_probe_trace_to_design(&mut app.state.results_parts(), signal);
    app.after_contribution();
    outcome
}

/// What the status line says now.
pub(crate) fn status_line(app: &RSpiceApp) -> Option<String> {
    app.state
        .workbench
        .prompt
        .as_ref()
        .map(|line| line.text.clone())
}

/// A finished 1 ms transient on the Waves sheet, the way James had it open:
/// `V(out)` swinging inside 4…6 V with its pane active, the trace selected,
/// and the solver's convergence evidence retained with no forced points.
pub(crate) fn waves_details_app() -> RSpiceApp {
    use rspice_app_state::state::{
        AnalysisResult, AnalysisType, RetainedTrace, TransientConvergenceEvidence,
    };
    let quality = rspice_core::diagnostics::ConvergenceQuality::default();
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Results);
    let time: Vec<f64> = (0..=200).map(|step| f64::from(step) * 5.0e-6).collect();
    let volts: Vec<f64> = time
        .iter()
        .map(|t| 5.0 + 0.9 * (std::f64::consts::TAU * 2.0e3 * t).sin())
        .collect();
    let mut analysis =
        AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new("V(out)", time.clone(), volts, "#ffbd2e"),
        ]);
    analysis.convergence = Some(std::sync::Arc::new(
        TransientConvergenceEvidence::capture(quality, &time, &rspice_core::abort_signal::NoAbort)
            .expect("convergence evidence"),
    ));
    app.state
        .model
        .simulation
        .start_run()
        .add_analysis(analysis);
    app.state.model.simulation.view.active_analysis_idx = Some(0);
    let run = app
        .state
        .model
        .simulation
        .active_run()
        .expect("retained run");
    let analysis_key =
        rspice_app_results::workbench::documents::result_document::AnalysisPresentationKey::new(
            run.dataset_id,
            &run.analyses[0],
        );
    let selected = rspice_results_ui::selection::SelectedResultTrace::from_run_indices(run, 0, 0)
        .expect("selected retained trace");
    app.state.results.results.session.selected_trace = Some(selected);
    app.state.results.results.session.viewer = ResultViewer::Waves;
    app.state.results.results.session.active_wave_pane = Some(
        rspice_app_results::workbench::documents::result_document::WavePanePresentationKey {
            analysis: analysis_key,
            unit: "V".to_owned(),
        },
    );
    // Y held at the 4…6 V the field showed James as `4.0000000 … 6.000`.
    rspice_app_results::workbench::documents::result_document::set_active_axis_range(
        &Tokens::default(),
        &mut app.state.results_parts(),
        PaneAxis::Y,
        Some((4.0, 6.0)),
    );
    app
}

/// Run the whole inspector at `width` the way the raster harness does — three
/// passes, the last one kept — and return what it painted and published.
pub(crate) fn run_inspector(
    app: &mut RSpiceApp,
    width: f32,
    height: f32,
) -> (
    Vec<egui::epaint::ClippedShape>,
    Vec<(egui::accesskit::NodeId, egui::accesskit::Node)>,
) {
    let ctx = egui::Context::default();
    ctx.set_os(egui::os::OperatingSystem::Nix);
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let input = || egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, height))),
        ..Default::default()
    };
    let mut last = None;
    for _ in 0..3 {
        last = Some(ctx.run_headless(input(), |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    show(ui, app, crate::feature_tests::dock_header_height())
                });
        }));
    }
    let output = last.expect("three passes ran");
    let nodes = output
        .platform_output
        .accesskit_update
        .map(|update| update.nodes)
        .unwrap_or_default();
    (output.shapes, nodes)
}

#[test]
fn full_results_cross_probe_navigates_to_design_after_exact_resolution() {
    let mut app = result_app_with_current_out_map(false);

    assert_eq!(cross_probe(&mut app, "V(out)"), Ok(()));

    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert_eq!(
        status_line(&app).as_deref(),
        Some("Selected conductor OUT from V(out).")
    );
    assert!(
        !app.state.workbench.dock_shows(
            rspice_app_workbench::workbench::state::workbench_session::ConsolePage::Plot
        )
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .wires
            .contains(&91)
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .net_highlight
            .is_wire_highlighted(91)
    );
}

#[test]
fn cross_probe_keeps_the_canonical_result_plotted_under_design() {
    let mut app = result_app_with_current_out_map(true);

    assert_eq!(cross_probe(&mut app, "V(out)"), Ok(()));

    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert!(
        app.state.workbench.offers_plot_page(
            app.state.platform.project_lifecycle.is_open(),
            app.state
                .model
                .simulation
                .retained
                .has_retained_result_dataset(),
        ) && app.state.workbench.dock_shows(
            rspice_app_workbench::workbench::state::workbench_session::ConsolePage::Plot
        )
    );
}

/// A device current shows its part: I(R1) selects and centres the resistor
/// the drawing calls R1 and opens Design there. A part the drawing does not
/// have, or an expression of currents, says so and stays in Results.
#[test]
fn cross_probing_a_device_current_selects_its_part() {
    use rspice_app_state::state::{Component, ComponentType, Point};
    let mut app = result_app_with_current_out_map(false);
    let place = Point::new(200, 0);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(Component::new(7, ComponentType::Resistor, place).with_name_value("R1", "1k"));

    let error = cross_probe(&mut app, "I(R9)").expect_err("the drawing has no R9");
    assert_eq!(error, "No sheet of this drawing has a part named R9.");
    let error = cross_probe(&mut app, "I(R1)-I(R9)").expect_err("an expression has no part");
    assert_eq!(
        error,
        "I(R1)-I(R9) is computed from other signals, so no one net or part carries it."
    );
    assert_eq!(app.state.workbench.workspace, Workspace::Results);

    cross_probe(&mut app, "I(R1)").expect("R1 is drawn");

    assert_eq!(
        status_line(&app).as_deref(),
        Some("Selected R1 from I(R1).")
    );
    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    let editor = &app.state.model.schematic.session.editor;
    assert!(editor.selection.has_component(7), "R1 is selected");
    assert_eq!(editor.center_request, Some(place), "and centred");
}

#[test]
fn stale_cross_probe_map_fails_without_leaving_results() {
    let mut app = result_app_with_current_out_map(true);
    app.state.model.schematic.add_wire(vec![
        rspice_app_state::state::Point::new(80, 0),
        rspice_app_state::state::Point::new(120, 0),
    ]);

    let error = cross_probe(&mut app, "V(out)").expect_err("topology mismatch must fail closed");

    assert!(error.contains("changed since this run"), "{error}");
    assert_eq!(app.state.workbench.workspace, Workspace::Results);
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .wires
            .is_empty()
    );
}

/// A trace read inside an instance the run did not draw has nowhere to go:
/// the inspector says so and the reader stays on Results.
#[test]
fn a_trace_read_inside_an_undrawn_instance_says_so_and_stays() {
    let mut app = result_app_with_current_out_map(false);

    let error = cross_probe(&mut app, "V(x1.out)").expect_err("X1 is not drawn");

    assert_eq!(
        error,
        "V(x1.out) is read inside /x1, which this run did not draw."
    );
    assert_eq!(app.state.workbench.workspace, Workspace::Results);
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .wires
            .is_empty()
    );
}

/// The engine scopes a cell drawn `amp` by the name the deck writes it
/// under, so its trace is `V(xamp.out)`. On that cell's sheet the trace is the
/// conductor the sheet draws, not a trace read elsewhere.
#[test]
fn cross_probe_finds_a_trace_scoped_by_the_written_instance_name() {
    let mut app = result_app_with_current_out_map(false);
    let view = app.state.model.workspace.content.active_view.clone();
    let view_type = app
        .state
        .model
        .workspace
        .content
        .active_view_type()
        .expect("the result app has its testbench open");
    let parent = rspice_app_state::state::CellViewRef::new(&view.library, "tb", &view.view);
    app.state
        .model
        .workspace
        .open_as_root(parent.clone(), view_type);
    app.state
        .model
        .workspace
        .descend_into("amp".to_owned(), view.clone(), view_type);
    install_block_map(&mut app, parent, view);

    cross_probe(&mut app, "V(xamp.out)").expect("the written scope is this occurrence");

    assert_eq!(
        status_line(&app).as_deref(),
        Some("Selected conductor OUT from V(xamp.out).")
    );
    assert_eq!(app.state.workbench.workspace, Workspace::Design);
}

/// What James read off the panel, pinned on the panel: each range field shows
/// the shortest form of its axis interval with the unit, a run that forced no
/// acceptance says nothing of convergence, and how the measurements were
/// computed is their section header's metadata.
#[test]
fn the_waves_details_panel_states_ranges_and_method_as_rows_and_meta() {
    let mut app = waves_details_app();
    let (_, nodes) = run_inspector(&mut app, INSPECTOR_DEFAULT_WIDTH, 2400.0);
    let value_of = |label: &str| {
        nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label) && node.value().is_some())
            .and_then(|(_, node)| node.value())
            .unwrap_or_else(|| panic!("no {label:?} row or field"))
            .to_owned()
    };
    assert_eq!(value_of("X range"), "0 \u{2026} 1 ms");
    assert_eq!(value_of("Y range"), "4 \u{2026} 6 V");
    assert!(
        !nodes
            .iter()
            .any(|(_, node)| node.label() == Some("LTE acceptances")),
        "a run that forced nothing has no convergence row"
    );
    // Linear interpolation between retained samples is how every
    // measurement in the product is taken, so the header does not say it.
    assert!(
        nodes.iter().any(|(_, node)| {
            node.role() == egui::accesskit::Role::Heading && node.label() == Some("Measurements")
        }),
        "the measurements header is gone"
    );
}

/// A deferred saved output is materialized from the inspector's run section,
/// whichever sheet is showing.
#[test]
fn materialize_in_the_run_section_evaluates_a_deferred_output() {
    use egui::accesskit::{Action, ActionRequest, Role, TreeId};

    let mut app = deferred_output_app();
    let ctx = egui::Context::default();
    ctx.set_os(egui::os::OperatingSystem::Nix);
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let pass = |app: &mut RSpiceApp, events: Vec<egui::Event>| {
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(INSPECTOR_DEFAULT_WIDTH, 2400.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        show(ui, app, crate::feature_tests::dock_header_height())
                    });
            },
        );
        output
            .platform_output
            .accesskit_update
            .map(|update| update.nodes)
            .unwrap_or_default()
    };
    let mut nodes = Vec::new();
    for _ in 0..3 {
        nodes = pass(&mut app, Vec::new());
    }
    let row_value = |nodes: &[(egui::accesskit::NodeId, egui::accesskit::Node)]| {
        nodes
            .iter()
            .find(|(_, node)| node.label() == Some("output_voltage") && node.value().is_some())
            .and_then(|(_, node)| node.value().map(str::to_owned))
    };
    assert_eq!(row_value(&nodes).as_deref(), Some("Not computed"));
    let materialize = nodes
        .iter()
        .find(|(_, node)| {
            node.role() == Role::Button && node.label() == Some("Compute output_voltage")
        })
        .map(|(id, _)| *id)
        .expect("the deferred output's row offers Compute");

    pass(
        &mut app,
        vec![egui::Event::AccessKitActionRequest(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: materialize,
            data: None,
        })],
    );
    // A job computes the output, and the result page takes it in.
    let status = |app: &RSpiceApp| {
        app.state.model.simulation.retained.runs[0].analyses[0].saved_output_receipts[0]
            .status
            .clone()
    };
    let started = std::time::Instant::now();
    while status(&app) == rspice_app_state::state::SavedOutputMaterializationStatus::Deferred {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "the output is not computed"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
        rspice_app_results::workbench::documents::result_document::prepare_viewer_state(
            &mut app.state.results_parts(),
        );
    }
    let nodes = pass(&mut app, Vec::new());

    assert_eq!(
        app.state.results.results.session.viewer,
        ResultViewer::Table
    );
    let analysis = &app.state.model.simulation.retained.runs[0].analyses[0];
    assert!(
        matches!(
            &analysis.saved_output_receipts[0].status,
            rspice_app_state::state::SavedOutputMaterializationStatus::Materialized {
                waveform_name,
                sample_count: 2,
                ..
            } if waveform_name == "output_voltage"
        ),
        "{:?}",
        analysis.saved_output_receipts[0].status
    );
    let materialized = analysis
        .waveforms
        .iter()
        .find(|wave| wave.name == "output_voltage")
        .expect("the materialized output is retained beside its source");
    assert_eq!(materialized.x.read_whole().unwrap()[..], [0.0, 1.0]);
    assert_eq!(materialized.y.read_whole().unwrap()[..], [0.0, 2.0]);
    assert_eq!(row_value(&nodes).as_deref(), Some("2 points"));
    assert!(
        !nodes
            .iter()
            .any(|(_, node)| node.label() == Some("Compute output_voltage")),
        "a materialized output offers Compute again"
    );
}

/// A finished transient on the sample table whose analysis saved one output
/// on demand: `output_voltage`, the recipe `V(out)` over the retained `out`.
fn deferred_output_app() -> RSpiceApp {
    use rspice_app_state::state::{
        AnalysisResult, AnalysisType, RetainedTrace, SavedOutputMaterializationStatus,
        SavedOutputReceipt, SimulationRun, SimulationRunLifecycle, SimulationRunProvenance,
    };
    let mut analysis =
        AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new("out", vec![0.0, 1.0], vec![0.0, 2.0], "#ffbd2e"),
        ]);
    analysis.saved_output_receipts.push(SavedOutputReceipt {
        scalar_unit: None,
        source_bindings: Some(rspice_app_state::state::SavedOutputSourceBindings {
            axis: rspice_app_state::state::SavedOutputAxis::Waveform {
                name: "out".to_owned(),
            },
            references: [(
                "v(out)".to_owned(),
                rspice_app_state::state::SavedOutputBoundSource::Waveform {
                    name: "out".to_owned(),
                },
            )]
            .into(),
        }),
        output_id: rspice_app_state::product::SavedOutputId::new(),
        output_revision: rspice_app_state::product::ObjectRevision::INITIAL,
        analysis_id: rspice_app_state::product::AnalysisInstanceId::new(),
        contract_digest: rspice_app_state::product::ContentDigest::from_bytes([0x7a; 32]),
        name: "output_voltage".to_owned(),
        source_expression: "V(out)".to_owned(),
        complex_policy: rspice_app_state::state::ComplexExpressionPolicy::Magnitude,
        output_kind: rspice_app_state::state::SavedOutputKind::RawVoltageOrCurrent,
        save: false,
        display_intent: rspice_app_state::state::SavedOutputDisplayIntent::Plot,
        status: SavedOutputMaterializationStatus::Deferred,
    });
    let mut run = SimulationRun::new(1);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.add_analysis(analysis);
    run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
        .expect("legacy fixture is explicitly classified");

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Results);
    app.state.model.simulation.retained.runs = vec![run].into();
    assert!(app.state.model.simulation.select_run(0));
    app.state.model.simulation.view.active_analysis_idx = Some(0);
    app.state.results.results.session.viewer = ResultViewer::Table;
    app
}

/// A run over a design variable opens at its nominal point, and the values of
/// its saved outputs stand under that point's name, `rload=1k`: the
/// temperature, which every point shares, tells none of them apart.
#[test]
fn saved_outputs_are_headed_by_the_swept_value_they_were_solved_at() {
    use rspice_app_state::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
    use rspice_app_state::state::AnalysisResultProvenance;
    use rspice_results::provenance::{
        AnalysisResultPvtPoint, AnalysisResultSweptAxis, AnalysisResultSweptValue,
    };
    use rspice_results::run_facts::RunFacts;
    use rspice_results::saved_output::{SavedOutputMaterializationStatus, ScalarOutputValue};

    let mut app = deferred_output_app();
    let mut run = app.state.model.simulation.retained.runs[0].clone();
    let solved = run.analyses.remove(0);
    let authored = AnalysisInstanceId::new();
    let mut facts = RunFacts::default();
    facts.add_temperature(27.0);
    for (id, (rload, value)) in (1..).zip([("500", 4.167), ("1k", 4.545), ("1.5k", 4.688)]) {
        facts.add_swept("rload", rload);
        let point = AnalysisResultPvtPoint::new("", None, 27.0, None, rload == "1k")
            .and_then(|point| {
                point.with_swept_values(vec![AnalysisResultSweptValue {
                    axis: AnalysisResultSweptAxis::Parameter,
                    name: "rload".to_owned(),
                    value: rload.to_owned(),
                }])
            })
            .expect("a point");
        let provenance = AnalysisResultProvenance::new_with_authored_source_domain(
            rspice_app_state::state::AnalysisResultSourceDomain::SimulationPlan,
            AnalysisInstanceId::new(),
            authored,
            ObjectRevision::INITIAL,
            ContentDigest::from_bytes([0x54; 32]),
            Vec::new(),
        )
        .expect("a source")
        .with_pvt_point(Some(point));
        let mut analysis = solved.clone().with_provenance(provenance);
        analysis.id = id;
        analysis.saved_output_receipts[0].status = SavedOutputMaterializationStatus::Evaluated {
            value: ScalarOutputValue::new(value).expect("a number"),
        };
        run.add_analysis(analysis);
    }
    run.facts = Some(facts);
    app.state.model.simulation.retained.runs = vec![run].into();
    app.state.model.simulation.place_shown_run(None);
    assert!(app.state.model.simulation.select_run(0));

    let read = |app: &mut RSpiceApp| {
        let (_, nodes) = run_inspector(app, INSPECTOR_DEFAULT_WIDTH, 2400.0);
        let heading = nodes
            .iter()
            .filter_map(|(_, node)| node.label())
            .find(|label| label.starts_with("Saved outputs"))
            .expect("the section is there")
            .to_owned();
        let value = nodes
            .iter()
            .find(|(_, node)| node.label() == Some("output_voltage"))
            .and_then(|(_, node)| node.value().map(str::to_owned))
            .expect("the output has a value");
        (heading, value)
    };
    let (heading, value) = read(&mut app);
    assert!(heading.contains("rload=1k"), "{heading}");
    assert!(value.starts_with("4.545"), "{value}");
    assert!(app.state.model.simulation.select_analysis(0));
    let (heading, value) = read(&mut app);
    assert!(heading.contains("rload=500"), "{heading}");
    assert!(value.starts_with("4.167"), "{value}");
}

/// The inspector's default width on a wide window and its floor in every
/// window class (`workbench::layout::inspector_width_bounds`).
pub(crate) const INSPECTOR_DEFAULT_WIDTH: f32 = 312.0;

/// The Phase Noise sheet's range fields state the units its axes read in,
/// as the waveform sheets' do: an offset in hertz with its prefix, and a
/// level in dBc/Hz written as it stands, never on a prefix. The curve is a
/// −20 dB/decade line through −80 dBc/Hz at 10 kHz, from 1 kHz to 10 MHz.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_phase_noise_range_fields_state_their_units() {
    use rspice_app_results::workbench::documents::result_document::test_fixtures::{
        completed_prepared_run, digest, stored_transient,
    };
    use rspice_app_state::state::{
        AnalysisResultFamilyMetadata, AnalysisType, PeriodicNoiseOutputQuantity,
    };
    let offsets: Vec<f64> = (0..=40)
        .map(|step| 1.0e3 * 10f64.powf(f64::from(step) / 10.0))
        .collect();
    let level: Vec<f64> = offsets
        .iter()
        .map(|offset| -80.0 - 20.0 * (offset / 1.0e4).log10())
        .collect();
    let (mut stored, _) = stored_transient(
        offsets,
        vec![("phase_noise(vco)".to_owned(), level)],
        Some([0x3d; 32]),
    );
    stored.analysis_type = AnalysisType::Pnoise;
    stored.label = "PNOISE".to_owned();
    stored.family_metadata = Some(AnalysisResultFamilyMetadata::PeriodicNoise {
        output_quantity: PeriodicNoiseOutputQuantity::PhaseNoiseDbcPerHz,
        carrier_frequency_hz: Some(2.4e9),
    });
    let mut run = completed_prepared_run(
        rspice_app_state::product::SimulationPlanId::new(),
        rspice_app_state::product::ObjectRevision::INITIAL,
        digest(0x3d),
    );
    run.add_analysis(stored);
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.model.simulation.retained.runs = vec![run].into();
    assert!(app.state.model.simulation.select_run(0));
    assert!(app.state.model.simulation.select_analysis(0));
    app.state.workbench.activate(Workspace::Results);
    app.state.results.results.session.viewer = ResultViewer::PhaseNoise;

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut frame = eframe::Frame::_new_kittest();
    let mut nodes = Vec::new();
    for index in 0..4 {
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 900.0))),
                time: Some(0.1 * f64::from(index)),
                focused: true,
                ..Default::default()
            },
            |ui| eframe::App::ui(&mut app, ui, &mut frame),
        );
        nodes = output
            .platform_output
            .accesskit_update
            .map(|update| update.nodes)
            .unwrap_or_default();
    }
    let value_of = |label: &str| {
        nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label) && node.value().is_some())
            .and_then(|(_, node)| node.value())
            .unwrap_or_else(|| panic!("no {label:?} field"))
            .to_owned()
    };
    let (x, y) = (value_of("X range"), value_of("Y range"));
    assert_eq!(x, "1 kHz \u{2026} 10 MHz");
    // The drawn interval holds the line's −60 … −140 dBc/Hz, whatever the
    // fit's headroom adds.
    let level = y
        .strip_suffix(" dBc/Hz")
        .unwrap_or_else(|| panic!("{y:?} states no dBc/Hz"));
    let (low, high) = level
        .split_once(" \u{2026} ")
        .unwrap_or_else(|| panic!("{y:?} is no interval"));
    let read = |end: &str| -> f64 {
        end.replace('\u{2212}', "-")
            .parse()
            .unwrap_or_else(|_| panic!("{end:?} in {y:?} is not written as it stands"))
    };
    assert!(read(low) <= -140.0 && read(high) >= -60.0, "{y:?}");
}
